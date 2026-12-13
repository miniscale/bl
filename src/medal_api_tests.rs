//! 勋章接口的本地协议测试：参数编码、风控响应、功能停止隔离和暂停让出限速门闩。
use super::*;
use std::io::{Read, Write};

// 单次回环服务读取完整请求后返回指定正文与响应头，不连接真实平台。
pub(super) fn mock(body: &'static str, headers: &'static str) -> (String, std::thread::JoinHandle<String>) {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let address = format!("http://{}", server.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let mut socket = loop {
            match server.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && start.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(5)),
                Err(error) => panic!("mock accept failed: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap(); socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut bytes = Vec::new(); let mut buffer = [0; 4096];
        let head = loop {
            if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") { break index + 4; }
            let count = socket.read(&mut buffer).unwrap(); assert!(count > 0 && bytes.len() < 65536); bytes.extend_from_slice(&buffer[..count]);
        };
        let length: usize = String::from_utf8_lossy(&bytes[..head]).lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
        }).unwrap_or(0);
        while bytes.len() < head + length { let count = socket.read(&mut buffer).unwrap(); assert!(count > 0); bytes.extend_from_slice(&buffer[..count]); }
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        socket.write_all(response.as_bytes()).unwrap(); String::from_utf8(bytes).unwrap()
    });
    (address, thread)
}
#[test]
fn medal_like_rejects_risk_header_and_shares_cooldown() {
    let (endpoint, server) = mock(r#"{"code":0,"data":{}}"#, "x-rid-result: 1\r\n");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let base = Api::new("DedeUserID=7; bili_jct=mock".into(), Arc::new(AtomicBool::new(false))).unwrap().with_test_endpoint(endpoint);
        let api = base.with_stop(Arc::new(AtomicBool::new(false))).unwrap();
        assert!(api.like_medal(7, 8, 9, 303).await.unwrap_err().to_string().contains("风控"));
        assert!(base.cooldown.load(Ordering::Relaxed) > now());
    });
    let request = server.join().unwrap();
    assert!(request.starts_with("POST /xlive/app-ucenter/v1/like_info_v3/like/likeReportV3"));
    assert_eq!(request.split_once("\r\n\r\n").unwrap().1, "click_time=303&room_id=8&anchor_id=9&uid=7&csrf=mock");
}
#[test]
fn medal_danmaku_uses_multipart_and_rejects_content_failure() {
    for body in [r#"{"code":0,"data":{"message":""}}"#, r#"{"code":0,"data":{"message":"blocked"}}"#] {
        let (endpoint, server) = mock(body, "");
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let result = runtime.block_on(async {
            Api::new("bili_jct=mock".into(), Arc::new(AtomicBool::new(false))).unwrap().with_test_endpoint(endpoint).medal_danmaku(8, "晚上好").await
        });
        assert_eq!(result.is_ok(), !body.contains("blocked"));
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /msg/send?web_location=0.0 "));
        assert!(request.contains("multipart/form-data; boundary="));
        assert!(request.contains("name=\"roomid\"\r\n\r\n8") && request.contains("name=\"msg\"\r\n\r\n晚上好"));
        assert!(request.contains("name=\"csrf\"\r\n\r\nmock") && request.contains("name=\"csrf_token\"\r\n\r\nmock"));
    }
}
#[test]
fn heartbeat_matches_script_payload() {
    let (endpoint, server) = mock(r#"{"code":0,"data":{}}"#, "");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async { Api::new(String::new(), Arc::new(AtomicBool::new(false))).unwrap().with_test_endpoint(endpoint).medal_heartbeat(123).await.unwrap(); });
    let request = server.join().unwrap();
    let query = request.lines().next().unwrap().split_whitespace().nth(1).unwrap().split_once('?').unwrap().1;
    let params: BTreeMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(&params["hb"]).unwrap(), b"60|123|1|0");
    assert_eq!(params["pf"], "web");
}
#[test]
fn independent_stop_does_not_stop_other_feature_or_drop_shared_gate() {
    let base = Api::new(String::new(), Arc::new(AtomicBool::new(false))).unwrap();
    let stop = Arc::new(AtomicBool::new(false)); let feature = base.with_stop(stop.clone()).unwrap();
    stop.store(true, Ordering::Relaxed);
    assert!(feature.guard().is_err()); assert!(base.guard().is_ok());
    assert!(Arc::ptr_eq(&base.gate, &feature.gate) && Arc::ptr_eq(&base.cooldown, &feature.cooldown));
    assert!(Arc::ptr_eq(&base.key, &feature.key) && Arc::ptr_eq(&base.request_gap_ms, &feature.request_gap_ms));
}
#[test]
fn paused_medal_does_not_hold_shared_pacing_gate() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let base = Api::new(String::new(), Arc::new(AtomicBool::new(false))).unwrap();
        let pause = Arc::new(AtomicBool::new(true)); let feature = base.with_pause(pause.clone());
        let first = feature.pace(); tokio::pin!(first);
        assert!(tokio::time::timeout(Duration::from_millis(100), &mut first).await.is_err());
        tokio::time::timeout(Duration::from_millis(100), base.pace()).await.unwrap().unwrap();
        drop(first); pause.store(false, Ordering::Relaxed);
    });
}
