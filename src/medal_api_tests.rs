//! 用本地回环服务核对勋章接口的请求编码、响应判定和发送间隔。
//! 同一账号的监控与勋章各自排队，共享保护性冷却。测试分别覆盖同一队列内的让行和两组请求之间的隔离。
//! 固定业务正文与响应头分别验证接受、拒绝和未知；发送间隔从上一条返回时起算，不能扣掉请求在途时间。
use super::*;
use std::io::Write;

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
        let request = crate::test_http::request(&mut socket).unwrap();
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        socket.write_all(response.as_bytes()).unwrap(); request
    });
    (address, thread)
}

#[test]
fn api_headers_match_page_method_and_trace_scope() {
    // 通过真实回环 HTTP 请求检查最终头部，包含勋章路径和普通 GET/POST 对照，避免全局替换 Referer。
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for (method, base, path, referer) in [
        ("POST", LIVE, MEDAL_LIKE, "https://t.bilibili.com/"),
        ("GET", TRACE, "/xlive/rdata-interface/v1/heartbeat/webHeartBeat", "https://t.bilibili.com/"),
        ("GET", LIVE, "/xlive/app-ucenter/v1/fansMedal/GetActivatedMedalInfo", "https://t.bilibili.com/"),
        ("GET", LIVE, "/xlive/web-ucenter/user/MedalWall", "https://t.bilibili.com/"),
        ("GET", LIVE, "/room/v1/Room/room_init", "https://live.bilibili.com/"),
        ("GET", MAIN, NAV, "https://live.bilibili.com/"),
        ("POST", MAIN, "/x/relation/modify", "https://live.bilibili.com/"),
        ("POST", LIVE, "/msg/send", "https://live.bilibili.com/"),
    ] {
        let (endpoint, server) = mock(r#"{"code":0,"data":{}}"#, "");
        // 此处只检查目标写入头部，完整指纹夹具使单请求服务无需额外处理 SPI。
        let api = Api::new("DedeUserID=7; bili_jct=mock; buvid3=mock; buvid4=fixture-buvid4".into(), Default::default()).unwrap().with_test_endpoint(endpoint);
        runtime.block_on(async {
            match path {
                MEDAL_LIKE => api.like_medal(7, 8, 9, 150).await,
                "/msg/send" => api.medal_danmaku(8, "晚上好").await,
                "/xlive/rdata-interface/v1/heartbeat/webHeartBeat" => api.medal_heartbeat(8).await,
                "/xlive/app-ucenter/v1/fansMedal/GetActivatedMedalInfo" => api.medal_detail(9).await.map(|_| ()),
                "/xlive/web-ucenter/user/MedalWall" => api.medal_wall(7).await.map(|_| ()),
                _ if method == "POST" => api.post(base, path, &[("fid", "9".into()), ("act", "1".into())]).await.map(|_| ()),
                _ => api.get(base, path, &[]).await.map(|_| ()),
            }.unwrap();
        });
        let request = server.join().unwrap();
        let (head, _) = request.split_once("\r\n\r\n").unwrap();
        let mut lines = head.lines();
        let mut request_line = lines.next().unwrap().split_whitespace();
        assert_eq!(request_line.next(), Some(method));
        assert_eq!(request_line.next().unwrap().split('?').next(), Some(path));
        let headers: Vec<_> = lines.map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name, value.trim())
        }).collect();
        let mut expected_headers = vec![
            ("Referer", referer),
            ("User-Agent", USER_AGENT),
            ("DNT", "1"),
        ];
        if base == TRACE {
            expected_headers.extend([
                ("Accept", "*/*"),
                ("sec-ch-ua", "\" Not A;Brand\";v=\"99\", \"Chromium\";v=\"99\""),
                ("sec-ch-ua-mobile", "?0"), ("sec-ch-ua-platform", "\"Windows\""),
            ]);
            assert!(!headers.iter().any(|(key, _)| key.eq_ignore_ascii_case("Accept-Language")));
        } else {
            expected_headers.extend([("Accept", "application/json, text/plain, */*"), ("Accept-Language", "zh-CN,zh;q=0.9")]);
            assert!(!headers.iter().any(|(key, _)| key.to_ascii_lowercase().starts_with("sec-ch-")));
        }
        if method == "POST" {
            expected_headers.push(("Origin", referer.trim_end_matches('/')));
        } else {
            assert!(!headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("Origin")), "{method} {path}: unexpected Origin");
        }
        for (name, expected) in expected_headers {
            let values: Vec<_> = headers.iter().filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| *value).collect();
            assert_eq!(values, vec![expected], "{method} {path}: {name}");
        }
        if method == "POST" && path == MEDAL_LIKE {
            let cookies: Vec<_> = headers.iter().filter(|(key, _)| key.eq_ignore_ascii_case("Cookie")).map(|(_, value)| *value).collect();
            assert_eq!(cookies.len(), 1, "{method} {path}: Cookie");
            assert_eq!(cookie_value(cookies[0], "DedeUserID"), Some("7"), "{method} {path}: DedeUserID");
            assert_eq!(cookie_value(cookies[0], "bili_jct"), Some("mock"), "{method} {path}: bili_jct");
            assert_eq!(cookie_value(cookies[0], "buvid3"), Some("mock"), "{method} {path}: buvid3");
            assert_eq!(cookie_value(cookies[0], "buvid4"), Some("fixture-buvid4"), "{method} {path}: buvid4");
            assert!(headers.iter().any(|(key, value)| key.eq_ignore_ascii_case("Content-Type") && value.starts_with("application/x-www-form-urlencoded")), "{method} {path}: expected form Content-Type");
        }
    }
}

#[test]
fn danmu_info_signs_room_and_web_location_together() {
    let (endpoint, server) = mock(r#"{"code":0,"data":{}}"#, "");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let api = Api::new(String::new(), Default::default()).unwrap().with_test_endpoint(endpoint);
    rt.block_on(async {
        assert!(api.danmu_info(0).await.unwrap_err().to_string().contains("房间号无效"));
        *api.key.lock().await = Some((now(), "fixture".into()));
        api.danmu_info(42).await.unwrap();
    });
    let request = server.join().unwrap();
    let target = request.split_whitespace().nth(1).unwrap();
    let query = target.strip_prefix("/xlive/web-room/v1/index/getDanmuInfo?").unwrap();
    let ts = url::form_urlencoded::parse(query.as_bytes()).find(|(key, _)| key == "wts").unwrap().1.parse().unwrap();
    assert_eq!(query, sign_query(&[("id", "42".into()), ("type", "0".into()), ("web_location", "444.8".into())], "fixture", ts));
}

#[test]
fn medal_like_accepts_zero_code_regardless_of_rid_header() {
    // 服务只接收一次请求。先传入两组越界值，最后核对实际收到的正文，确保无效参数在本地被拦下。
    let (endpoint, server) = mock(r#"{"code":0,"data":{}}"#, "x-rid-result: 1\r\n");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let base = Api::new("DedeUserID=7; bili_jct=mock; buvid3=mock; buvid4=fixture-buvid4".into(), Arc::new(AtomicBool::new(false))).unwrap().with_test_endpoint(endpoint);
        let api = base.for_medals(Default::default()).unwrap();
        for invalid in [0, 301] {
            assert!(api.like_medal(7, 8, 9, invalid).await.unwrap_err().to_string().contains("点赞参数无效"));
        }
        api.like_medal(7, 8, 9, 150).await.unwrap();
        assert_eq!(base.cooldown_seconds(), 0);
    });
    let request = server.join().unwrap();
    assert!(request.starts_with("POST /xlive/app-ucenter/v1/like_info_v3/like/likeReportV3"));
    assert_eq!(request.split_once("\r\n\r\n").unwrap().1, "click_time=150&room_id=8&anchor_id=9&uid=7&csrf=mock");
}
#[test]
fn like_distinguishes_incomplete_response_from_rejection_without_false_cooldown() {
    // 对照相同响应头下的几种正文。缺失或无法解析的业务码只能算结果未知，明确的业务错误才计入拒绝。
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for (body, rejected, reason) in [
        (r#"{"data":{}}"#, false, "缺少code"),
        (r#"{"code":false}"#, false, "缺少code或格式无效"),
        ("<html>", false, "不是有效JSON"),
        (r#"{"code":-400}"#, true, "-400"),
        (r#"{"code":-352}"#, true, "-352"),
    ] {
        let (endpoint, server) = mock(body, "x-rid-result: 2\r\n");
        let api = Api::new("bili_jct=mock; buvid3=mock; buvid4=fixture-buvid4".into(), Default::default()).unwrap().with_test_endpoint(endpoint);
        let error = rt.block_on(api.like_medal(7, 8, 9, 300)).unwrap_err();
        server.join().unwrap();
        assert_eq!(error.is::<MedalRejected>(), rejected);
        assert!(error.to_string().contains(reason));
        assert_eq!(api.cooldown_seconds(), 0);
    }
}
#[tokio::test]
async fn verification_rejects_join_without_blocking_other_rooms() {
    let (endpoint, server) = mock(r#"{"code":-352,"message":"需要进行验证码校验"}"#, "");
    let api = Api::new("bili_jct=test-only".into(), Default::default()).unwrap().with_test_endpoint(endpoint);
    let monitor = api.with_stop(Default::default()).unwrap();
    let error = api.join_red(1, 2, 3, 4).await.unwrap_err();
    server.join().unwrap();
    assert!(error.is::<JoinRejected>() && error.to_string().contains("错误码 -352"));
    assert_eq!(monitor.cooldown_seconds(), 0);
    monitor.guard().unwrap();
}

#[test]
fn monitor_limit_blocks_account_writes_and_result_checks() {
    // 监控触发冷却后，结果核查与勋章写入都应在本地返回同一种冷却错误，无需服务端再次拒绝。
    let (endpoint, server) = mock(r#"{"code":-412}"#, "");
    let api = Api::new("bili_jct=mock".into(), Default::default()).unwrap().with_test_endpoint(endpoint);
    let monitor = api.with_stop(Default::default()).unwrap();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        assert!(monitor.room_base_info(&[8]).await.unwrap_err().to_string().contains("-412"));
        assert!(monitor.anchor_check(8).await.unwrap_err().is::<CooldownActive>());
        assert!(api.clone().for_result_check(|| true).guard().unwrap_err().is::<CooldownActive>());
        let medal = api.for_medals(Default::default()).unwrap();
        assert!(medal.medal_danmaku(8, "晚上好").await.unwrap_err().is::<CooldownActive>());
        assert!(api.cooldown_seconds() > 0);
    });
    assert!(server.join().unwrap().contains("getRoomBaseInfo"));
}

#[tokio::test]
async fn danmaku_gap_survives_failed_request_and_new_batch_without_blocking_reads() {
    // 首条明确拒绝仍须占用跨批次弹幕间隔；下一条等待期间普通查询应独立通过 HTTP 发送队列。
    let (endpoint, first) = mock(r#"{"code":-400}"#, "");
    let api = Api::new("bili_jct=mock".into(), Default::default()).unwrap().with_test_endpoint(endpoint);
    assert!(api.medal_danmaku(8, "晚上好").await.unwrap_err().is::<MedalRejected>());
    assert!(first.join().unwrap().contains("/msg/send"));
    let last = api.danmaku_return.lock().await.unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let next = api.with_stop(Default::default()).unwrap().with_test_endpoint(endpoint);
    let second = tokio::net::TcpListener::from_std({
        listener.set_nonblocking(true).unwrap();
        listener
    }).unwrap();
    let send = next.medal_danmaku(9, "你好");
    tokio::pin!(send);
    // 超时只结束这次等待，保留同一个发送任务。它仍在等待弹幕间隔时，普通查询应能取得请求队列的使用权。
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut send).await.is_err());
    let (endpoint, read) = mock(r#"{"code":0,"data":{}}"#, "");
    let reader = api.clone().with_test_endpoint(endpoint);
    tokio::time::timeout(Duration::from_secs(1), reader.anchor_check(9)).await.unwrap().unwrap();
    read.join().unwrap();
    let receive = async {
        let (socket, _) = second.accept().await.unwrap();
        // 从上一条被拒绝后记录的返回时刻计起，到这里就停止计时，排除第二次读取正文和响应的耗时。
        let elapsed = last.elapsed();
        let mut socket = socket.into_std().unwrap();
        tokio::task::spawn_blocking(move || {
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            assert!(crate::test_http::request(&mut socket).unwrap().contains("/msg/send"));
            socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"code\":0,\"data\":{}}").unwrap();
        }).await.unwrap();
        elapsed
    };
    let (sent, elapsed) = tokio::time::timeout(Duration::from_secs(8), async {tokio::join!(send, receive)}).await.unwrap();
    sent.unwrap();
    assert!(elapsed >= Duration::from_secs(5), "second connection after {elapsed:?}");
}

#[test]
fn medal_danmaku_uses_multipart_and_rejects_content_failure() {
    // 两次响应的顶层业务码都为零，仍须检查内容处理结果，并核对中文弹幕在实际表单中的编码。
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
    // 解码真实 GET 参数，固定心跳字段顺序、房间号和平台值；接口成功不用于推断观看任务已经完成。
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
    // 这里只替换停止标记，仍使用原请求池。比较共享对象身份，以免彼此独立的副本因初始值相同而通过测试。
    let base = Api::new(String::new(), Arc::new(AtomicBool::new(false))).unwrap();
    let stop = Arc::new(AtomicBool::new(false)); let feature = base.with_stop(stop.clone()).unwrap();
    stop.store(true, Ordering::Relaxed);
    assert!(feature.guard().is_err()); assert!(base.guard().is_ok());
    assert!(Arc::ptr_eq(&base.gate, &feature.gate) && Arc::ptr_eq(&base.cooldown, &feature.cooldown));
    assert!(Arc::ptr_eq(&base.key, &feature.key) && Arc::ptr_eq(&base.request_gap_ms, &feature.request_gap_ms));
}
#[test]
fn paused_medal_does_not_hold_shared_pacing_gate() {
    // 同一 API 池只给一份副本加暂停，短超时证明它尚未放行，同时基础副本仍能取得排队锁。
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

#[tokio::test]
async fn medal_and_red_pocket_requests_progress_with_the_other_pool_locked() {
    // 同时验证锁身份、下一时隙和动态间隔，避免只因首次请求无等待就误判两个功能已经隔离。
    let (wall_endpoint, wall_server) = mock(r#"{"code":0,"data":{"list":[]}}"#, "");
    let (red_endpoint, red_server) = mock(r#"{"code":0,"data":{"list":[]}}"#, "");
    let base = Api::new(String::new(), Default::default()).unwrap().with_test_endpoint(red_endpoint);
    let monitor = base.with_stop(Default::default()).unwrap();
    let medal = base.for_medals(Default::default()).unwrap().with_test_endpoint(wall_endpoint);
    base.set_request_gap_ms(7100);
    base.set_medal_gap_ms(2100);
    // 轮流锁住一侧的队列并请求另一侧。限时短于两边的配置间隔，可发现误用同一个排队锁的情况。
    let limit = Duration::from_secs(2);
    {
        let _monitor_gate = monitor.gate.lock().await;
        let _monitor_poll = monitor.poll_turn.lock().await;
        let _monitor_key = monitor.key.lock().await;
        assert!(!Arc::ptr_eq(&monitor.key, &medal.key));
        tokio::time::timeout(limit, medal.get(LIVE, "/xlive/web-ucenter/user/MedalWall", &[]))
            .await.expect("wall blocked by monitor").unwrap();
    }
    {
        let _medal_gate = medal.gate.lock().await;
        let _medal_poll = medal.poll_turn.lock().await;
        tokio::time::timeout(limit, monitor.get(LIVE, "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList", &[]))
            .await.expect("red pocket blocked by wall").unwrap();
    }
    assert!(wall_server.join().unwrap().contains("/MedalWall"));
    assert!(red_server.join().unwrap().contains("/RedPocketActiveList"));
    // 新勋章批次应沿用原来的下一次可发送时刻，调整其间隔也不应改动监控的间隔。
    let next_batch = base.for_medals(Default::default()).unwrap();
    assert!(Arc::ptr_eq(&medal.gate, &next_batch.gate));
    for (pool, gap) in [(&monitor, 7100), (&next_batch, 2100)] {
        let gate = pool.gate.lock().await;
        assert_eq!(gate.next - gate.last.unwrap(), Duration::from_millis(gap));
    }
    base.set_medal_gap_ms(500);
    assert_eq!(medal.request_gap_ms.load(Ordering::Relaxed), 500);
    assert_eq!(monitor.request_gap_ms.load(Ordering::Relaxed), 7100);
    monitor.set_request_gap_ms(1600);
    assert_eq!(next_batch.request_gap_ms.load(Ordering::Relaxed), 500);
    medal.start_shared_cooldown();
    assert!(monitor.guard().unwrap_err().is::<CooldownActive>());
}

#[tokio::test]
async fn discovery_backlog_yields_after_one_turn_and_keeps_fifo() {
    // 目标是发现请求组之间让出机会，每个写入与查询仍经过同一 pace 发送时隙分配，不能绕过限速。
    // 先锁住发送入口，逐个轮询到等待状态，固定入队次序，避免依赖异步执行器碰巧以某个顺序调度。
    let base = Api::new(String::new(), Default::default()).unwrap();
    base.request_gap_ms.store(1, Ordering::Relaxed);
    let gate = base.gate.lock().await;
    let deadline = base.before(now() + 60);
    let mut order = Vec::new();
    let mut waiting = futures_util::stream::FuturesUnordered::new();
    use futures_util::StreamExt;
    for (index, (api, path, kind)) in [
        (&base, "/Anchor/Check", RequestKind::Poll),
        (&base, "/RedPocketActiveList", RequestKind::Poll),
        (&base, "/getRoomBaseInfo", RequestKind::Poll),
        (&base, "/room_init", RequestKind::Poll),
        (&base, ANCHOR_JOIN, RequestKind::Write),
        (&deadline, "/room_init", RequestKind::Poll),
        (&base, "/Anchor/Check", RequestKind::Result),
    ].into_iter().enumerate() {
        waiting.push(async move { api.admit(path, kind).await.unwrap(); index });
        assert!(futures_util::poll!(waiting.next()).is_pending());
    }
    drop(gate);
    while let Some(index) = waiting.next().await { order.push(index); }
    // 第一项发现请求之后，写入、有截止时间的查询和结果核查先通过，积压的普通发现请求仍保持原顺序。
    assert_eq!(order, [0, 4, 5, 6, 1, 2, 3]);
}
