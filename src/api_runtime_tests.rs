//! 验证同一基础客户端派生的监控任务如何共享限速、独立管理连接，以及何时可取消请求。
//! 回环服务专门分段返回写请求的正文，以区分收到响应头与完整接收业务结果。
use super::*;
use std::io::{Read, Write};
use std::sync::Mutex as StdMutex;

/// 每条连接分配编号，便于证明同任务复用连接、不同任务不共用连接。
struct KeepAliveServer {
    endpoint: String,
    release: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    requests: Arc<StdMutex<Vec<(usize, String)>>>,
    post_seen: std::sync::mpsc::Receiver<usize>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl KeepAliveServer {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let release = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let (seen_tx, post_seen) = std::sync::mpsc::channel();
        let finished = done.clone();
        let response_release = release.clone();
        let received = requests.clone();
        let thread = std::thread::spawn(move || {
            let mut clients = Vec::new();
            let mut connection = 0;
            let lifetime = std::time::Instant::now();
            while !finished.load(Ordering::Relaxed) && lifetime.elapsed() < Duration::from_secs(10) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        connection += 1;
                        let id = connection;
                        let done = finished.clone();
                        let release = response_release.clone();
                        let requests = received.clone();
                        let seen = seen_tx.clone();
                        clients.push(std::thread::spawn(move || {
                            if stream.set_nonblocking(false).is_err()
                                || stream.set_read_timeout(Some(Duration::from_millis(100))).is_err()
                                || stream.set_write_timeout(Some(Duration::from_secs(1))).is_err() { return; }
                            let mut buffered = Vec::new();
                            while !done.load(Ordering::Relaxed) && lifetime.elapsed() < Duration::from_secs(10) {
                                let Some(request) = read_request(&mut stream, &mut buffered, &done, lifetime) else { break; };
                                let post = request.starts_with("POST ");
                                requests.lock().unwrap().push((id, request));
                                let body = r#"{"code":0,"data":{"accepted":true}}"#;
                                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n", body.len());
                                if stream.write_all(head.as_bytes()).is_err() { break; }
                                if post {
                                    // 先送出半段正文，再通知测试线程可以关闭另一个运行时。
                                    // 由测试线程控制剩余正文何时写出，避免依赖网络延迟制造竞争。
                                    let split = body.len() / 2;
                                    if stream.write_all(&body.as_bytes()[..split]).is_err() || stream.flush().is_err() { break; }
                                    let _ = seen.send(id);
                                    while !release.load(Ordering::Relaxed) && !done.load(Ordering::Relaxed)
                                        && lifetime.elapsed() < Duration::from_secs(10) {
                                        std::thread::sleep(Duration::from_millis(5));
                                    }
                                    let _ = stream.write_all(&body.as_bytes()[split..]);
                                    break;
                                }
                                if stream.write_all(body.as_bytes()).is_err() || stream.flush().is_err() { break; }
                            }
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
            for client in clients { let _ = client.join(); }
        });
        Self { endpoint, release, done, requests, post_seen, thread: Some(thread) }
    }
}
impl Drop for KeepAliveServer {
    fn drop(&mut self) {
        // 先释放分段响应再通知所有连接退出，测试中途断言失败也不会把服务线程留在等待正文的状态。
        self.release.store(true, Ordering::Relaxed);
        self.done.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}
// 每条连接跨请求保留缓冲区。按声明的正文长度只取走当前请求，预读的下一条仍留在缓冲区。
// 短暂的读取超时允许重新检查停止信号，整个服务另有 10 秒期限，防止失败用例拖住线程回收。
fn read_request(stream: &mut std::net::TcpStream, buffered: &mut Vec<u8>, done: &AtomicBool, lifetime: std::time::Instant) -> Option<String> {
    let mut buffer = [0; 4096];
    loop {
        if done.load(Ordering::Relaxed) || lifetime.elapsed() >= Duration::from_secs(10) || buffered.len() > 65536 { return None; }
        if let Some(index) = buffered.windows(4).position(|part| part == b"\r\n\r\n") {
            let head = index + 4;
            let length = String::from_utf8_lossy(&buffered[..head]).lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.eq_ignore_ascii_case("content-length") { value.trim().parse::<usize>().ok() } else { None }
            }).unwrap_or(0);
            if length > 65536 { return None; }
            if buffered.len() >= head + length {
                let request = String::from_utf8_lossy(&buffered[..head + length]).into_owned();
                buffered.drain(..head + length);
                return Some(request);
            }
        }
        match stream.read(&mut buffer) {
            Ok(0) => return None,
            Ok(count) => buffered.extend_from_slice(&buffer[..count]),
            Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {},
            Err(_) => return None,
        }
    }
}

// 在检查取消结果前一直持锁，确保请求能在排队阶段退出，无需等持锁任务返回。
#[test]
fn stopped_signing_does_not_wait_for_another_tasks_key_lock() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let stop = Arc::new(AtomicBool::new(false));
        let api = Api::new(String::new(), stop.clone()).unwrap();
        let held = api.key.lock().await;
        let request = api.signed(&[]); tokio::pin!(request);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut request).await.is_err());
        stop.store(true, Ordering::Relaxed);
        let error = tokio::time::timeout(Duration::from_millis(500), &mut request).await
            .expect("signing must cancel while the shared key lock is still held").unwrap_err();
        assert!(error.to_string().contains("取消未发送"));
        drop(held);
    });
}

// 故意不释放队列锁，确认冷却检查覆盖等待锁本身，不能依赖拿到时隙后的最终守卫才取消。
#[test]
fn queued_pacing_observes_cooldown_before_the_gate_is_released() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let api = Api::new(String::new(), Arc::new(AtomicBool::new(false))).unwrap();
        let held = api.gate.lock().await;
        let request = api.pace(); tokio::pin!(request);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut request).await.is_err());
        api.cooldown.store(now() + 300, Ordering::Relaxed);
        let error = tokio::time::timeout(Duration::from_millis(500), &mut request).await
            .expect("queued requests must observe cooldown while the shared gate is still held").unwrap_err();
        assert!(error.to_string().contains("风控冷却"));
        drop(held);
    });
}

// 保持限速锁被占用，分别关闭补查和启动冷却。检查放行时间、发送标记、服务器请求数，
// 再放行一条正常补查作对照，排除请求一直无法到达模拟服务的情况。
#[test]
fn pending_result_checks_cancel_before_admission_and_do_not_use_a_slot() {
    let server = KeepAliveServer::new();
    let api = Api::new(String::new(), Arc::new(AtomicBool::new(false))).unwrap()
        .with_test_endpoint(server.endpoint.clone());
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        for cooldown in [false, true] {
            let enabled = Arc::new(AtomicBool::new(true));
            let flag = enabled.clone();
            let result = api.clone().for_result_check(move || flag.load(Ordering::Relaxed));
            let held = api.gate.lock().await;
            let request = result.anchor_check(2);
            tokio::pin!(request);
            assert!(tokio::time::timeout(Duration::from_millis(20), &mut request).await.is_err());
            if cooldown { api.cooldown.store(now() + 60, Ordering::Relaxed); }
            else { enabled.store(false, Ordering::Relaxed); }
            let error = tokio::time::timeout(Duration::from_secs(1), &mut request).await.unwrap().unwrap_err();
            assert_eq!(error.is::<LocalCancellation>(), !cooldown);
            assert!(held.last.is_none());
            assert_eq!(result.result_sent_at(), None);
            api.cooldown.store(0, Ordering::Relaxed);
            drop(held);
        }
        assert!(server.requests.lock().unwrap().is_empty());
        let retry = api.clone().for_result_check(|| true);
        retry.anchor_check(2).await.unwrap();
        assert!(retry.result_sent_at().is_some());
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    });
}

// 同一路径分别当作轮询和补查。热更新日志设置后，实际请求数保持不变，
// 各阶段的可见性应随设置变化，且同一次请求的可见日志都应携带相同编号。
#[test]
fn network_logs_follow_live_stage_and_type_filters_without_raw_payloads() {
    use crate::model::{Config, View};
    let server = KeepAliveServer::new();
    let shared = Arc::new(StdMutex::new(View::default()));
    let api = Api::new("bili_jct=test-only".into(), Arc::new(AtomicBool::new(false))).unwrap()
        .with_test_endpoint(server.endpoint.clone()).with_logs(shared.clone());
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let path = "/placeholder/Check";
        let params = [("query", "private-test-text".to_owned())];
        api.get(LIVE, path, &params).await.unwrap();
        assert!(shared.lock().unwrap().logs.is_empty());
        let mut cfg = Config { log_requests: true, log_responses: true, log_network_poll: false, ..Default::default() };
        shared.lock().unwrap().configure_logs(Arc::new(cfg.clone()));
        api.get(LIVE, path, &params).await.unwrap();
        let result = api.clone().for_result_check(|| true);
        result.get(LIVE, path, &params).await.unwrap();
        cfg.log_request_start = false;
        cfg.log_responses = false;
        shared.lock().unwrap().configure_logs(Arc::new(cfg));
        result.get(LIVE, path, &params).await.unwrap();
    });
    let state = shared.lock().unwrap();
    let events = state.logs.iter().map(|row| row.event).collect::<Vec<_>>();
    let kind = RequestKind::Result;
    assert_eq!(events, [LogEvent::Start(kind), LogEvent::End(kind), LogEvent::Response(kind), LogEvent::End(kind)]);
    let first = state.logs[0].request.unwrap();
    assert_eq!(first.kind, kind);
    assert_eq!(first.encoding, "GET · 查询字符串");
    assert_eq!(first.fields, 1);
    assert_eq!(state.logs[1].request, Some(first));
    assert_eq!(state.logs[2].request, Some(first));
    assert!(state.logs[2].response.is_none());
    assert_ne!(state.logs[3].request.unwrap().id, first.id);
    for row in state.logs.iter() {
        assert!(row.contains("天选开奖核对"));
        for private in ["private-test-text", "test-only", "placeholder", "accepted"] {
            assert!(!row.contains(private) && !format!("{:?}", row.request).contains(private));
        }
    }
    assert_eq!(server.requests.lock().unwrap().len(), 4);
    let data = json!({"winner_list":[{"name":"private"}], "private-key":"private"});
    assert_eq!(response_shape(&data, true), "对象 2 个字段");
    assert_eq!(response_shape(&data, false), "对象 2 个字段 · winner_list 1 项");
}

// 使用既有回环 mock 真正经过 Api -> View -> writer -> FTS -> 延迟正文读取。
// Cookie、参数与 JSON 的任意编号不属于检索键；返回的业务数据不能被日志脱敏修改。
async fn archived_lottery_probe(logs: Shared, post: bool, path: &str, params: &[(&str, String)], marker: &str) -> crate::logging::RequestInfo {
    let raw = match marker {
        "detail-get" => r#"{"code":0,"data":{"detail":"detail-get","token":"never-response","id":99997531}}"#,
        "detail-draw" => r#"{"code":0,"data":{"detail":"detail-draw","token":"never-response","id":99997531}}"#,
        "detail-winners" => r#"{"code":0,"data":{"detail":"detail-winners","token":"never-response","id":99997531}}"#,
        "detail-anchor" => r#"{"code":0,"data":{"detail":"detail-anchor","token":"never-response","id":99997531}}"#,
        "detail-unrelated" => r#"{"code":0,"data":{"detail":"detail-unrelated","token":"never-response","id":99997531}}"#,
        "detail-switch" => r#"{"code":0,"data":{"detail":"detail-switch","token":"never-response","id":99997531}}"#,
        _ => panic!("unknown fixture"),
    };
    let (endpoint, server) = super::medal_tests::mock(raw, "");
    let mut api = Api::new("SESSDATA=never-cookie; bili_jct=never-csrf".into(), Default::default()).unwrap()
        .with_test_endpoint(endpoint).with_logs(logs.clone());
    if path.ends_with("/RedPocketGetWinners") { api = api.for_result_check(|| true); }
    let value = if post { api.post(LIVE, path, params).await } else { api.get(LIVE, path, params).await }.unwrap();
    assert_eq!(value["detail"], marker);
    assert_eq!(value["token"], "never-response");
    let request = server.join().unwrap();
    assert!(request.starts_with(&format!("{} {path}", if post { "POST" } else { "GET" })));
    if post { assert!(request.contains("csrf=never-csrf")); }
    let state = logs.lock().unwrap();
    let request = state.logs.iter().rev().find_map(|row| row.request).expect("probe must enable a network stage");
    request
}

fn archived_lottery_config() -> crate::model::Config {
    crate::model::Config {
        log_level: "all".into(), log_queue: false, log_requests: true,
        log_request_start: true, log_request_end: true, log_responses: true,
        log_response_summary: false, log_persist: true, log_network_persist: true,
        log_response_persist: true, log_restore: false, log_merge_repeats: false,
        ..Default::default()
    }
}

#[tokio::test]
async fn lottery_api_archive_search_and_response_survive_restart_without_cross_run_leaks() {
    use crate::{log_archive::{tests::Temp, Filter}, logging::ResponseBody};
    let temp = Temp::new().unwrap();
    let cfg = archived_lottery_config();
    let (view, worker, archive) = temp.launch(cfg.clone()).unwrap();
    let params = [("room_id", "41682".into()), ("lot_id", "29212676".into()),
        ("uid", "876543210".into()), ("session_id", "never-parameter".into())];
    let mut expected = Vec::new();
    for (post, path, marker) in [
        (false, "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo", "detail-get"),
        (true, RED_DRAW, "detail-draw"),
        (false, "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners", "detail-winners"),
    ] {
        expected.push((archived_lottery_probe(view.clone(), post, path, &params, marker).await, marker));
    }
    // Check 没有活动号参数，任意返回 id 也不能让它按活动号命中。
    let anchor = archived_lottery_probe(view.clone(), false, "/xlive/lottery-interface/v1/Anchor/Check",
        &[("roomid", "41682".into())], "detail-anchor").await;
    assert_eq!(anchor.lookup.lottery_id, None);
    let unrelated = archived_lottery_probe(view.clone(), false, "/x/relation", &params, "detail-unrelated").await;
    assert_eq!(unrelated.lookup, RequestLookup::default());
    let filter = Filter { category: "网络".into(), keyword: "29212676".into(), ..Default::default() };
    let page = archive.query(filter.clone(), 0, 50).unwrap();
    assert_eq!(page.total, 9, "GetInfo / Draw / GetWinners 的开始、状态与响应都应命中");
    let by_room = archive.query(Filter { keyword: "41682".into(), ..filter.clone() }, 0, 50).unwrap();
    assert_eq!(by_room.total, 9, "GetWinners 不声明房间参数；本例额外传入也不应擅自索引");
    assert_eq!(by_room.rows.iter().filter(|row| row.request_id == Some(anchor.id)).count(), 3);
    for (request, marker) in &expected {
        assert_eq!(request.kind, match *marker { "detail-draw" => RequestKind::Write, "detail-winners" => RequestKind::Result, _ => RequestKind::Poll });
        let rows = page.rows.iter().filter(|row| row.request_id == Some(request.id)).collect::<Vec<_>>();
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert!(row.response.is_none() && row.request.is_none());
            assert!(row.line.contains("请求 #") && row.line.contains("参数 4 项"));
            assert!(row.line.contains(request.endpoint.unwrap()));
            let body = archive.response(row.seq).unwrap().unwrap();
            assert!(body.contains(marker) && !body.contains("never-response"));
            assert!(!row.line.contains(marker));
        }
    }
    for excluded in ["876543210", "99997531", "never-cookie", "never-csrf", "never-parameter", "never-response", "detail-get"] {
        assert_eq!(archive.query(Filter { keyword: excluded.into(), ..filter.clone() }, 0, 50).unwrap().total, 0, "unexpected key {excluded}");
    }
    for csv in [false, true] {
        let text = std::fs::read_to_string(archive.export(filter.clone(), csv).unwrap()).unwrap();
        assert!(text.contains("29212676") && text.contains("RedPocketDraw"));
        for excluded in ["never-", "detail-get", "detail-draw", "876543210", "99997531"] { assert!(!text.contains(excluded)); }
    }
    let old = page.rows.iter().find(|row| row.request_id == Some(expected[0].0.id)).unwrap().clone();
    drop(worker);
    let (next, _worker, archive) = temp.launch(cfg).unwrap();
    let history = archive.query(Filter { previous: true, ..filter.clone() }, 0, 50).unwrap();
    assert_eq!(history.total, 9);
    // 显式复用旧运行的请求编号，不能靠全局原子计数“碰巧”避免串正文。
    next.lock().unwrap().log_response(expected[0].0,
        Some(ResponseBody::sanitized(&json!({"data":"new-run-only"}))), |_| "新运行响应".into());
    let newest = archive.query(filter.clone(), 0, 1).unwrap().rows[0].seq;
    assert!(archive.response(newest).unwrap().unwrap().contains("new-run-only"));
    assert!(archive.response(old.seq).unwrap().unwrap().contains("detail-get"));
    assert!(!archive.response(old.seq).unwrap().unwrap().contains("new-run-only"));
    let removed = archive.delete(Filter { previous: true, snapshot: Some(history.snapshot), ..filter.clone() }).unwrap();
    assert_eq!(removed.count, 9, "删除与查询须命中同一批网络摘要");
    assert_eq!(archive.response(old.seq).unwrap(), None);
    assert!(archive.response(newest).unwrap().unwrap().contains("new-run-only"));
}

#[tokio::test]
async fn lottery_api_archive_respects_stage_capture_and_persistence_switches() {
    use crate::log_archive::{tests::Temp, Filter};
    // 可见事件数和归档数分别断言，防止保存开关被误当成采集开关。
    for case in 0..9 {
        let mut cfg = archived_lottery_config();
        let (visible, saved, body) = match case {
            0 => { cfg.log_request_start = false; (2, 2, true) }
            1 => { cfg.log_requests = false; (1, 1, true) }
            2 => { cfg.log_responses = false; (2, 2, false) }
            3 => { cfg.log_network_persist = false; (3, 0, false) }
            4 => { cfg.log_response_persist = false; (3, 3, false) }
            5 => { cfg.log_persist = false; (3, 0, false) }
            6 => { cfg.log_response_summary = true; (3, 3, false) }
            7 => { cfg.log_request_end = false; (2, 2, true) }
            _ => { cfg.log_response_redact = false; (3, 3, true) }
        };
        let temp = Temp::new().unwrap();
        let (view, _worker, archive) = temp.launch(cfg).unwrap();
        archived_lottery_probe(view.clone(), false, "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo",
            &[("room_id", "41682".into()), ("lot_id", "29212676".into())], "detail-switch").await;
        let state = view.lock().unwrap();
        assert_eq!(state.logs.iter().filter(|row| row.request.is_some()).count(), visible, "case {case}");
        assert!(state.logs.iter().filter(|row| row.request.is_some()).all(|row| row.matches_keyword("29212676")));
        drop(state);
        let filter = Filter { keyword: "29212676".into(), category: "网络".into(), ..Default::default() };
        let page = archive.query(filter.clone(), 0, 50).unwrap();
        assert_eq!(page.total, saved, "case {case}");
        for row in &page.rows {
            let response = archive.response(row.seq).unwrap();
            assert_eq!(response.is_some(), body, "case {case}");
            if let Some(response) = response { assert_eq!(response.contains("never-response"), case == 8); }
        }
        for csv in [false, true] {
            if saved > 0 {
                let export = std::fs::read_to_string(archive.export(filter.clone(), csv).unwrap()).unwrap();
                assert!(!export.contains("detail-switch") && !export.contains("never-response"));
            }
        }
    }
}

#[tokio::test]
async fn response_redaction_changes_only_future_bodies_not_request_templates() {
    use crate::log_archive::{tests::Temp, Filter};

    let mut cfg = archived_lottery_config();
    assert!(cfg.log_response_redact);
    let temp = Temp::new().unwrap();
    let (view, _worker, archive) = temp.launch(cfg.clone()).unwrap();
    let mut captured = Vec::new();
    for redact in [true, false, true] {
        cfg.log_response_redact = redact;
        view.lock().unwrap().configure_logs(Arc::new(cfg.clone()));
        let request = archived_lottery_probe(
            view.clone(),
            true,
            "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketDraw",
            &[("lot_id", "29212676".into())],
            "detail-switch",
        )
        .await;
        captured.push((request, redact));
    }

    let state = view.lock().unwrap();
    let page = archive.query(Filter::default(), 0, 50).unwrap();
    let mut first_template = None;
    for (request, redact) in captured {
        let row = state
            .logs
            .iter()
            .find(|row| row.request == Some(request) && row.response.is_some())
            .unwrap();
        let template = row.request_template.as_deref().unwrap();
        assert!(template.contains("Cookie: [已隐藏]"));
        for value in ["29212676", "never-cookie", "never-csrf", "never-response"] {
            assert!(!template.contains(value));
        }
        assert_eq!(template, *first_template.get_or_insert(template));
        let body = row.response.as_ref().unwrap().json();
        assert_eq!(body.contains("never-response"), !redact);

        let saved = page
            .rows
            .iter()
            .find(|row| row.request_id == Some(request.id))
            .unwrap();
        assert_eq!(
            archive.request_template(saved.seq).unwrap().as_deref(),
            Some(template)
        );
        assert_eq!(archive.response(saved.seq).unwrap().as_deref(), Some(body));
    }
}

#[tokio::test]
async fn cancelled_lottery_queue_is_searchable_without_sending_a_request() {
    use crate::log_archive::{tests::Temp, Filter};
    let temp = Temp::new().unwrap();
    let mut cfg = archived_lottery_config();
    cfg.log_queue = true;
    cfg.log_requests = false;
    cfg.log_responses = false;
    let (view, _worker, archive) = temp.launch(cfg).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let api = Api::new(String::new(), stop.clone()).unwrap()
        .with_test_endpoint("http://127.0.0.1:1".into()).with_logs(view.clone());
    let held = api.gate.lock().await;
    let params = [("room_id", "41682".into()), ("lot_id", "29212676".into())];
    let pending = api.get(LIVE, "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo", &params);
    tokio::pin!(pending);
    assert!(tokio::time::timeout(Duration::from_millis(20), &mut pending).await.is_err());
    stop.store(true, Ordering::Relaxed);
    assert!(tokio::time::timeout(Duration::from_secs(1), pending).await.unwrap().unwrap_err().is::<LocalCancellation>());
    assert!(held.last.is_none());
    let page = archive.query(Filter { keyword: "29212676".into(), category: "网络".into(), ..Default::default() }, 0, 50).unwrap();
    assert_eq!(page.total, 1);
    assert!(page.rows[0].line.contains("已取消") && page.rows[0].line.contains("房间 41682"));
    assert_eq!(archive.response(page.rows[0].seq).unwrap(), None);
}

#[tokio::test]
async fn result_diagnostic_filter_keeps_lottery_lookup_when_reenabled() {
    use crate::log_archive::{tests::Temp, Filter};
    let temp = Temp::new().unwrap();
    let mut cfg = archived_lottery_config();
    cfg.log_network_result = false;
    let (view, _worker, archive) = temp.launch(cfg.clone()).unwrap();
    let params = [("lot_id", "29212676".into())];
    let (endpoint, server) = super::medal_tests::mock(r#"{"code":0,"data":{}}"#, "");
    let api = Api::new(String::new(), Default::default()).unwrap().with_test_endpoint(endpoint)
        .with_logs(view.clone()).for_result_check(|| true);
    api.get(LIVE, "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners", &params).await.unwrap();
    server.join().unwrap();
    assert!(view.lock().unwrap().logs.iter().all(|row| row.request.is_none()));
    let filter = Filter { keyword: "29212676".into(), category: "网络".into(), ..Default::default() };
    assert_eq!(archive.query(filter.clone(), 0, 50).unwrap().total, 0);
    cfg.log_network_result = true;
    view.lock().unwrap().configure_logs(Arc::new(cfg));
    let request = archived_lottery_probe(view.clone(), false,
        "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners", &params, "detail-winners").await;
    assert_eq!(request.kind, RequestKind::Result);
    assert_eq!(request.lookup.lottery_id, Some(29212676));
    assert_eq!(archive.query(filter, 0, 50).unwrap().total, 3);
}

// 仅开启响应日志，覆盖成功、明确拒绝、缺少业务码以及非 JSON 四种返回。
// 同时比较调用方拿到的数据和日志留存的副本，防止日志脱敏改写业务数据。
#[test]
fn response_only_mode_keeps_the_envelope_and_preserves_business_results() {
    use crate::model::{Config, View};
    let shared = Arc::new(StdMutex::new(View::default()));
    shared.lock().unwrap().configure_logs(Arc::new(Config {
        log_responses: true, log_response_summary: false, ..Default::default()
    }));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for (raw, ok) in [
        (r#"{"code":0,"message":"ok","data":{"by_room_ids":{"9":{"title":"直播中","token":"private"}}}}"#, true),
        (r#"{"code":-400,"message":"参数错误","data":null}"#, false),
        (r#"{"message":"missing code","data":[]}"#, false),
        ("<html>private</html>", false),
    ] {
        let (endpoint, server) = super::medal_tests::mock(raw, "");
        let api = Api::new("SESSDATA=never-log".into(), Arc::new(AtomicBool::new(false))).unwrap()
            .with_test_endpoint(endpoint).with_logs(shared.clone());
        let result = rt.block_on(api.room_base_info(&[9]));
        server.join().unwrap();
        assert_eq!(result.is_ok(), ok);
        let state = shared.lock().unwrap();
        let row = state.logs.back().unwrap();
        assert_eq!(row.event, LogEvent::Response(RequestKind::Poll));
        if let Ok(mut expected) = serde_json::from_str::<Value>(raw) {
            if ok {
                assert_eq!(result.unwrap(), expected["data"]);
                expected["data"]["by_room_ids"]["9"]["token"] = json!("[已隐藏]");
            }
            let json = row.response.as_ref().unwrap().json();
            assert_eq!(serde_json::from_str::<Value>(json).unwrap(), expected);
            assert!(!json.contains("never-log") && !json.contains("private"));
        } else {
            assert!(row.response.is_none() && row.contains("未保留正文"));
        }
    }
    assert_eq!(shared.lock().unwrap().logs.len(), 4);
}

// 允许声明长度与实际正文不符。读完参与表单再断开，确保故障发生在读取响应正文时。
async fn join_with_body(body: Vec<u8>, declared: usize, logs: Shared) -> Result<Value> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let started = Arc::new(AtomicBool::new(false));
    let api = Api::new("bili_jct=test-only".into(), Default::default()).unwrap()
        .with_test_endpoint(endpoint).with_logs(logs).with_write_started(started.clone());
    let serve = async {
        let mut socket = listener.accept().await.unwrap().0.into_std().unwrap();
        tokio::task::spawn_blocking(move || {
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            socket.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
            let request = crate::test_http::request(&mut socket).unwrap();
            assert!(request.starts_with(&format!("POST {RED_DRAW} ")));
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n").unwrap();
            socket.write_all(&body).unwrap();
        }).await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(api.join_red(1, 2, 3, 4), serve)
    }).await.expect("参与请求应在一次响应后结束");
    assert!(started.load(Ordering::Relaxed));
    result
}

// HTTP 200 不能证明拿到了业务回执。分别制造正文截断和超限，检查阶段日志仍关联同一请求且不留残缺正文。
#[tokio::test]
async fn failed_join_bodies_log_bytes_and_reason_under_the_original_request() {
    use crate::model::{Config, View};
    let limit = 2 * 1024 * 1024;
    let partial = br#"{"code":0,"data":"private"#;
    for (body, declared, reason, class) in [
        (partial.to_vec(), partial.len() + 10, "读取响应中断，结果可能未知", Some(TransportClass::Body)),
        (vec![b' '; limit + 1], limit + 1, "接口响应超过2MiB限制", None),
    ] {
        let shared = Arc::new(StdMutex::new(View::default()));
        shared.lock().unwrap().configure_logs(Arc::new(Config {
            log_requests: true, log_responses: true, log_response_summary: false, ..Default::default()
        }));
        let received = body.len();
        let error = join_with_body(body, declared, shared.clone()).await.unwrap_err();
        assert_eq!(error.to_string(), reason);
        assert_eq!(error.downcast_ref::<TransportFailure>().map(|failure| failure.0), class);
        if let Some(class) = class {
            let chain = error.chain().map(ToString::to_string).collect::<Vec<_>>();
            assert_eq!(chain.iter().map(String::as_str).collect::<Vec<_>>(), vec![reason, class.label()]);
        }
        let state = shared.lock().unwrap();
        let kind = RequestKind::Write;
        let events = state.logs.iter().map(|row| row.event).collect::<Vec<_>>();
        assert_eq!(events, [LogEvent::Start(kind), LogEvent::End(kind), LogEvent::Response(kind)]);
        let request = state.logs[0].request.unwrap();
        assert!(state.logs[1].contains("HTTP 200"));
        assert!(state.logs.iter().all(|row| row.request == Some(request) && row.response.is_none()));
        let failure = &state.logs[2];
        assert!(failure.contains(reason) && failure.contains(&format!("{received} 字节")));
        if let Some(class) = class {
            assert!(failure.contains(class.label()));
        }
        assert!(!failure.contains("private") && !failure.contains("test-only"));
    }
}

// 每种传输原因必须有独立稳定标签，再令多个谓词同时成立，确认超时、域名解析和连接错误的优先级。
#[test]
fn transport_classes_have_distinct_stable_labels_and_prefer_specific_causes() {
    use TransportClass::*;
    let cases = [
        ((true, false, false, false, false, false, false), Timeout),
        ((false, true, false, false, false, false, false), Dns),
        ((false, false, true, false, false, false, false), Connect),
        ((false, false, false, false, false, false, true), Request),
        ((false, false, false, false, false, true, false), Body),
        ((false, false, false, false, true, false, false), Decode),
        ((false, false, false, true, false, false, false), Builder),
        ((false, false, false, false, false, false, false), Other),
    ];
    let mut labels = std::collections::HashSet::new();
    for ((timeout, dns, connect, builder, decode, body, request), expected) in cases {
        let class = TransportClass::from_predicates(timeout, dns, connect, builder, decode, body, request);
        assert_eq!(class, expected);
        assert!(labels.insert(class.label()), "duplicate transport label: {}", class.label());
    }
    assert_eq!(labels.len(), cases.len());
    assert_eq!(TransportClass::from_predicates(true, true, true, true, true, true, true), Timeout);
    assert_eq!(TransportClass::from_predicates(false, true, true, false, false, false, true), Dns);
    assert_eq!(TransportClass::from_predicates(false, false, true, false, false, false, true), Connect);
}

#[test]
fn send_failures_carry_stable_class_without_echoing_request_details() {
    use crate::model::{Config, View};
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let logs = || {
        let shared = Arc::new(StdMutex::new(View::default()));
        shared.lock().unwrap().configure_logs(Arc::new(Config { log_requests: true, ..Default::default() }));
        shared
    };
    // 本地构造失败：无效请求头不会发起连接，错误链与 End 日志仍应给出稳定分类。
    let shared = logs();
    let api = Api::new("SESSDATA=never-log; bili_jct=test-only; invalid=\0".into(), Arc::new(AtomicBool::new(false)))
        .unwrap().with_test_endpoint("http://127.0.0.1:1".into()).with_logs(shared.clone());
    let error = runtime.block_on(api.join_red(1, 2, 3, 4)).unwrap_err();
    let message = "提交网络异常，结果未知；不自动重提";
    assert_eq!(error.to_string(), message);
    assert_eq!(error.downcast_ref::<TransportFailure>().map(|failure| failure.0), Some(TransportClass::Builder));
    let chain = error.chain().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(chain.iter().map(String::as_str).collect::<Vec<_>>(), vec![message, TransportClass::Builder.label()]);
    {
        let state = shared.lock().unwrap();
        let events = state.logs.iter().map(|row| row.event).collect::<Vec<_>>();
        assert_eq!(events, [LogEvent::Start(RequestKind::Write), LogEvent::End(RequestKind::Write)]);
        let end = &state.logs[1];
        assert!(end.contains("未收到响应") && end.contains(TransportClass::Builder.label()));
        for row in state.logs.iter() {
            for private in ["never-log", "test-only", "invalid", "127.0.0.1"] {
                assert!(!row.contains(private), "{row:?}");
            }
        }
    }
    // 连接被拒：诊断只显示分类，不回显端点、查询值或 Cookie。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let shared = logs();
    let api = Api::new("SESSDATA=never-log; bili_jct=test-only".into(), Arc::new(AtomicBool::new(false)))
        .unwrap().with_test_endpoint(endpoint.clone()).with_logs(shared.clone());
    let error = runtime.block_on(api.get(LIVE, "/x/relation", &[("fid", "987654321".into())])).unwrap_err();
    let message = "网络连接失败或超时";
    assert_eq!(error.to_string(), message);
    assert_eq!(error.downcast_ref::<TransportFailure>().map(|failure| failure.0), Some(TransportClass::Connect));
    let chain = error.chain().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(chain.iter().map(String::as_str).collect::<Vec<_>>(), vec![message, TransportClass::Connect.label()]);
    let state = shared.lock().unwrap();
    let end = state.logs.back().unwrap();
    assert_eq!(end.event, LogEvent::End(RequestKind::Poll));
    assert!(end.contains("未收到响应") && end.contains(TransportClass::Connect.label()));
    for private in [endpoint.as_str(), "never-log", "test-only", "987654321", "fid="] {
        assert!(!end.contains(private), "{end:?}");
    }
}

// 合法 JSON 后补空白使总长恰好 2 MiB，应允许读取；随后截断响应，关闭日志时也不能旁路输出错误正文。
#[tokio::test]
async fn response_limit_is_inclusive_and_disabled_logs_stay_empty_on_interruption() {
    let shared = Arc::new(StdMutex::new(crate::model::View::default()));
    let mut body = br#"{"code":0,"data":true}"#.to_vec();
    body.resize(2 * 1024 * 1024, b' ');
    let limit = body.len();
    assert_eq!(join_with_body(body, limit, shared.clone()).await.unwrap(), true);
    let error = join_with_body(vec![b'{'], 2, shared.clone()).await.unwrap_err();
    assert_eq!(error.to_string(), "读取响应中断，结果可能未知");
    assert!(shared.lock().unwrap().logs.is_empty());
}

// 任务 A 连续查询两次证明连接确实可复用，任务 B 在另一个运行时发起写入。
// 等服务端发送部分正文后关闭 A，再放行剩余正文，检查 B 的连接编号、结果和发送标记。
#[test]
fn task_runtime_shutdown_preserves_another_tasks_sent_post() {
    let server = KeepAliveServer::new();
    let base = Api::new("bili_jct=mock".into(), Arc::new(AtomicBool::new(false))).unwrap()
        .with_test_endpoint(server.endpoint.clone());
    let a_stop = Arc::new(AtomicBool::new(false));
    let b_stop = Arc::new(AtomicBool::new(false));
    let a = base.with_stop(a_stop.clone()).unwrap();
    let started = Arc::new(AtomicBool::new(false));
    let b = base.with_stop(b_stop.clone()).unwrap().with_write_started(started.clone());
    assert!(Arc::ptr_eq(&a.gate, &b.gate) && Arc::ptr_eq(&a.key, &b.key) && Arc::ptr_eq(&a.cooldown, &b.cooldown));
    let (warmed_tx, warmed) = std::sync::mpsc::channel();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let mut shutdown = Some(shutdown_tx);
    let (a_finished_tx, a_finished) = std::sync::mpsc::channel();
    let a_thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let result = runtime.block_on(async move {
            for _ in 0..2 {
                tokio::time::timeout(Duration::from_secs(2), a.get(LIVE, "/mock/warm", &[])).await.context("warm GET timed out")??;
                // 给 HTTP/1 调度器时间，将已完整消费的连接归还空闲池。
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            warmed_tx.send(()).context("warm observer closed")?;
            shutdown_rx.await.context("shutdown command closed")?;
            Ok::<_, anyhow::Error>(())
        });
        runtime.shutdown_timeout(Duration::from_millis(500));
        let _ = a_finished_tx.send(result);
    });
    let (b_finished_tx, b_finished) = std::sync::mpsc::channel();
    let mut b_thread = None;
    let outcome = (|| -> Result<()> {
        warmed.recv_timeout(Duration::from_secs(3)).context("task A did not warm its keep-alive connection")?;
        b_thread = Some(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let result = runtime.block_on(async move {
                tokio::time::timeout(Duration::from_secs(4), b.join_red(1, 2, 3, 4)).await.context("task B POST timed out")?
            });
            runtime.shutdown_timeout(Duration::from_millis(500));
            let _ = b_finished_tx.send(result);
        }));
        let post_connection = server.post_seen.recv_timeout(Duration::from_secs(3)).context("POST headers and partial response were not observed")?;
        ensure!(started.load(Ordering::Relaxed), "POST sent marker must be set before shutdown");
        // 模拟应用的全局暂停，同时停止两个功能；任务 B 仍须保留已发送请求的响应。
        b_stop.store(true, Ordering::Relaxed);
        a_stop.store(true, Ordering::Relaxed);
        shutdown.take().unwrap().send(()).map_err(|_| anyhow::anyhow!("task A shutdown channel closed"))?;
        a_finished.recv_timeout(Duration::from_secs(2)).context("task A runtime shutdown did not finish")??;
        // 此时任务 A 的运行时已关闭，服务端仍未给任务 B 发送后半段正文。
        server.release.store(true, Ordering::Relaxed);
        let value = b_finished.recv_timeout(Duration::from_secs(3)).context("task B did not finish after body release")??;
        ensure!(value["accepted"] == true && started.load(Ordering::Relaxed), "sent POST result or marker was lost");
        let requests = server.requests.lock().unwrap();
        let warm_connections: Vec<_> = requests.iter().filter(|(_, request)| request.starts_with("GET /mock/warm ")).map(|(id, _)| *id).collect();
        ensure!(warm_connections.len() == 2 && warm_connections[0] == warm_connections[1], "task A must actually reuse its own HTTP/1 connection: {requests:?}");
        ensure!(post_connection != warm_connections[0], "separate task runtimes must not share a keep-alive connection");
        Ok(())
    })();
    // 无论用例成功还是回归失败，都先释放响应并清理线程，再断言最终结果。
    server.release.store(true, Ordering::Relaxed);
    server.done.store(true, Ordering::Relaxed);
    if let Some(shutdown) = shutdown.take() { let _ = shutdown.send(()); }
    let a_join = a_thread.join();
    let b_join = b_thread.map(|thread| thread.join());
    drop(server);
    a_join.unwrap();
    if let Some(result) = b_join { result.unwrap(); }
    outcome.unwrap();
}

// 业务接口未登录只触发复核，复核失败不能恢复写入。直到同一 Cookie 的导航核验成功，写前守卫才放行。
#[tokio::test]
async fn unverified_login_stays_blocked_through_failed_checks_until_successful_nav() {
    let api = Api::new("DedeUserID=7; bili_jct=mock; SESSDATA=mock".into(), Default::default()).unwrap();
    let (endpoint, server) = super::medal_tests::mock(r#"{"code":-101}"#, "");
    assert!(api.clone().with_test_endpoint(endpoint).get(MAIN, "/x/relation", &[]).await.is_err());
    server.join().unwrap();
    assert!(api.login_unverified());
    assert!(!api.expired(), "业务接口 -101 只标记未确认，不能直接宣判过期");
    assert!(api.take_login_check());
    // 复核连续失败时不清除未确认标记；写前守卫仍在本地拦截，不访问测试端点。
    for _ in 0..2 {
        let (endpoint, server) = super::medal_tests::mock(r#"{"code":-400,"message":"temporarily unavailable"}"#, "");
        let probe = api.clone().with_test_endpoint(endpoint);
        assert!(crate::login::verify(&probe).await.is_err());
        server.join().unwrap();
        assert!(api.login_unverified());
        assert!(!api.expired());
        let blocked = api.clone().with_test_endpoint("http://127.0.0.1:1".into())
            .post(LIVE, "/x/relation/modify", &[]).await.unwrap_err();
        assert!(blocked.to_string().contains("登录异常"));
    }
    // 待办可再次置位；成功核验由既有 fetch_nav 清除未确认标记，随后写请求放行。
    api.request_login_check();
    assert!(api.take_login_check());
    let (endpoint, server) = super::medal_tests::mock(
        r#"{"code":0,"data":{"mid":7,"isLogin":true,"uname":"tester"}}"#, "");
    let probe = api.clone().with_test_endpoint(endpoint);
    assert_eq!(crate::login::verify(&probe).await.unwrap(), "tester · UID 7");
    server.join().unwrap();
    assert!(!api.login_unverified());
    let (endpoint, server) = super::medal_tests::mock(r#"{"code":0,"data":{}}"#, "");
    let write = api.clone().with_test_endpoint(endpoint);
    assert!(write.post(LIVE, "/x/relation/modify", &[("fid", "8".into()), ("act", "1".into())]).await.is_ok());
    assert!(server.join().unwrap().starts_with("POST /x/relation/modify "));
}
