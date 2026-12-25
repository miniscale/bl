//! 用内存中的对端控制消息顺序，并从调度器接收端核对事件及连接代次。
//! 收发测试缩短心跳周期。退避测试直接设置认证与回复时间，沿用生产环境的周期计算。
use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::{duplex, DuplexStream};
use tokio_tungstenite::tungstenite::protocol::Role;

const PERIOD: Duration = Duration::from_millis(100);
type Events = mpsc::Receiver<(u64, u64, SocketEvent)>;
type Peer = WebSocketStream<DuplexStream>;

#[test]
fn handshake_preserves_upgrade_headers_without_sending_credentials() {
    let request = handshake_request("wss://first.bilibili.com/sub").unwrap();
    assert_eq!(request.uri().path(), "/sub");
    let headers = request.headers();
    assert_eq!(headers["upgrade"], "websocket");
    assert_eq!(headers["origin"], "https://live.bilibili.com");
    assert_eq!(headers["user-agent"], concat!("BiliLotteryRust/", env!("CARGO_PKG_VERSION")));
    assert!(headers.contains_key("sec-websocket-key"));
    assert!(!headers.contains_key("cookie"));
    assert!(!headers.contains_key("sec-ch-ua"));
}

// 固定房间和连接代次，接收辅助函数逐次断言这两个值，避免事件内容正确却投递到另一连接的假通过。
fn mock_session() -> (Session, Events) {
    let (sender, receiver) = mpsc::channel(8);
    let session = Session {
        room: 31368705,
        generation: 4,
        sender,
        url: Some("wss://first.bilibili.com:443/sub".into()),
        opened: None,
        last_reply: None,
        stage: "弹幕接收",
    };
    (session, receiver)
}

// 双向内存流跳过网络握手，保留 WebSocket 帧和业务包编解码。先读走首个请求，
// 由各用例决定何时回复，便于分别观察认证前后的行为。
async fn start() -> (Peer, Events, Api) {
    let (local, remote) = duplex(8192);
    let client = WebSocketStream::from_raw_socket(local, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(remote, Role::Server, None).await;
    let (mut session, events) = mock_session();
    let api = Api::new(String::new(), Default::default()).unwrap();
    let worker = api.clone();
    tokio::spawn(async move {
        let result = session.exchange(client, 12, "mock-key", PERIOD, &worker).await;
        session.finish(0, result).await;
    });
    let auth = recv(&mut server).await.into_data();
    assert_eq!(&auth[8..12], &7u32.to_be_bytes());
    let data: Value = serde_json::from_slice(&auth[16..]).unwrap();
    assert_eq!(data["roomid"], 31368705);
    assert_eq!(data["key"], "mock-key");
    (server, events, api)
}

async fn recv(peer: &mut Peer) -> Message {
    timeout(Duration::from_secs(3), peer.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

async fn event(events: &mut Events) -> SocketEvent {
    let (room, generation, event) = timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((room, generation), (31368705, 4));
    event
}

fn packet(op: u32, body: &[u8]) -> Message {
    Message::Binary(codec::encode(op, body).into())
}

// 先发送一条过早的业务消息，再把两份认证回复拼在同一帧中。
// 最后一条开奖消息应排在正常关闭之前，且队列中只能出现一次 Open。
#[tokio::test]
async fn auth_precedes_heartbeat_and_last_lottery_precedes_close() {
    let (mut peer, mut events, _) = start().await;
    peer.send(packet(5, br#"{"cmd":"ANCHOR_LOT_START"}"#))
        .await
        .unwrap();
    assert!(
        timeout(PERIOD * 2, peer.next()).await.is_err(),
        "认证前发出了心跳"
    );
    assert!(events.is_empty());
    let auth = codec::encode(8, br#"{"code":0}"#);
    peer.send(Message::Binary(auth.repeat(2).into()))
        .await
        .unwrap();
    assert!(matches!(event(&mut events).await, SocketEvent::Open));
    for _ in 0..4 {
        assert_eq!(recv(&mut peer).await, packet(2, b"{}"));
        peer.send(packet(3, &500u32.to_be_bytes())).await.unwrap();
    }
    peer.send(packet(5, br#"{"cmd":"ANCHOR_LOT_AWARD","data":{"id":3}}"#))
        .await
        .unwrap();
    peer.close(None).await.unwrap();
    assert!(matches!(event(&mut events).await, SocketEvent::Lottery(v) if v["data"]["id"] == 3));
    assert!(matches!(
        event(&mut events).await,
        SocketEvent::Closed(_, None)
    ));
    assert!(events.is_empty());
}

// 每次收到心跳都返回普通聊天消息，验证有网络流量也不能代替业务心跳回复。
#[tokio::test]
async fn ordinary_messages_do_not_hide_missing_heartbeat_replies() {
    let (mut peer, mut events, _) = start().await;
    peer.send(packet(8, br#"{"code":0}"#)).await.unwrap();
    assert!(matches!(event(&mut events).await, SocketEvent::Open));
    for _ in 0..2 {
        assert_eq!(recv(&mut peer).await, packet(2, b"{}"));
        peer.send(packet(5, br#"{"cmd":"DANMU_MSG"}"#))
            .await
            .unwrap();
    }
    assert!(
        matches!(event(&mut events).await, SocketEvent::Closed(_, Some(reason)) if reason.contains("心跳回复超时"))
    );
}

// 认证被拒时只应收到带错误码的关闭事件，服务端原文不应出现在错误说明里。
#[tokio::test]
async fn rejected_auth_never_reports_connected_or_exposes_server_text() {
    let (mut peer, mut events, api) = start().await;
    peer.send(packet(8, br#"{"code":-101,"message":"mock-key"}"#))
        .await
        .unwrap();
    let SocketEvent::Closed(retry, Some(error)) = event(&mut events).await else {
        panic!()
    };
    assert!(error.contains("-101") && !error.contains("mock-key"));
    assert!(api.take_login_check());
    assert!(!api.expired());
    assert_eq!(retry.delay, 30);
    assert!(events.is_empty());
}

// 模拟 Windows 连接重置，核对日志中的房主名称、错误码出现次数和等待时间，
// 再用含重复项和无效项的新列表验证地址轮换及回绕。
#[test]
fn reset_is_reported_once_and_retry_rotates_only_among_trusted_hosts() {
    let (session, _) = mock_session();
    let error = WsError::Io(io::Error::from_raw_os_error(10054));
    let SocketEvent::Closed(retry, reason) = session.closed(0, Err(error.into())) else {
        panic!()
    };
    let view = Arc::new(Mutex::new(crate::model::View::default()));
    view.lock().unwrap().rooms.push(crate::model::RoomSnapshot {
        source: 631, id: 31368705, name: "星河放映厅".into(), ..Default::default()
    });
    retry.report(&view, 31368705, reason);
    let mut state = view.lock().unwrap();
    let warning = state.logs.take_warning().unwrap();
    assert!(warning.contains("星河放映厅") && !warning.contains("31368705"));
    assert_eq!(state.logs.len(), 1);
    let log = &state.logs[0];
    assert_eq!(log.event, LogEvent::Always);
    assert_eq!(log.matches("10054").count(), 1);
    assert!(log.contains("弹幕接收") && log.contains("8 秒后") && log.contains("继续轮询"));
    assert!(!retry.ready());
    let info = json!({"host_list":[
        {"host":"first.bilibili.com"}, {"host":"first.bilibili.com","wss_port":443},
        {"host":"other.invalid/path.bilibili.com"}, {"host":"bad.bilibili.com","wss_port":70000},
        {"host":"second.bilibili.com", "wss_port":"443"}
    ]});
    let next = choose_url(&info, retry.last_url.as_deref()).unwrap();
    assert_eq!(next, "wss://second.bilibili.com:443/sub");
    assert_eq!(
        choose_url(&info, Some(&next)).unwrap(),
        retry.last_url.unwrap()
    );
    assert!(choose_url(&json!({"host_list":[{"host":"invalid.test"}]}), None).is_err());
}

// 每轮都模拟连接已打开四个周期。只在最后一轮补上心跳回复，验证退避从上限回到下限。
#[test]
fn normal_closes_back_off_until_heartbeat_is_stable() {
    let mut previous = 0;
    for expected in [3, 6, 12, 24, 48, 60, 60, 3] {
        let (mut session, _) = mock_session();
        session.opened = Some(Instant::now() - HEARTBEAT * 4);
        if previous == 60 && expected == 3 {
            session.last_reply = Some(Instant::now());
        }
        let SocketEvent::Closed(retry, _) = session.closed(previous, Ok(())) else {
            panic!()
        };
        assert_eq!(retry.delay, expected);
        previous = retry.delay;
    }
}

#[test]
fn socket_reset_backs_off_separately_until_stable() {
    let mut previous = 0;
    for expected in [8, 16, 32, 64, 120, 120, 8] {
        let (mut session, _) = mock_session();
        session.opened = Some(Instant::now() - HEARTBEAT * 4);
        if previous == 120 && expected == 8 { session.last_reply = Some(Instant::now()); }
        let reset = WsError::Io(io::Error::from(io::ErrorKind::ConnectionReset));
        let error = anyhow::Error::new(reset).context("socket receive");
        let SocketEvent::Closed(retry, _) = session.closed(previous, Err(error)) else { panic!() };
        assert_eq!(retry.delay, expected);
        previous = retry.delay;
    }
    let (mut session, _) = mock_session();
    session.opened = None;
    let error = anyhow::Error::new(io::Error::from_raw_os_error(10054)).context("node lookup");
    let SocketEvent::Closed(retry, _) = session.closed(0, Err(error)) else { panic!() };
    assert_eq!(retry.delay, 30);
}
