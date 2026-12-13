//! 跨运行时 HTTP 回归测试：独立连接池、共享限速，以及停止后保留已发送 POST 的正文。
//! 本地持久连接服务故意分段返回正文，以区分收到响应头与完整接收结果。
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
        self.release.store(true, Ordering::Relaxed);
        self.done.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}
// 完整消费请求正文后再处理下一条，保留缓冲区中的后续请求，并限制长度与生命周期。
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
        let result = api.clone().for_result_check();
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
        // 此时任务 A 的运行时已关闭，任务 B 仍只收到半段响应正文。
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
