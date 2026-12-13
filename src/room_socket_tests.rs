use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::{duplex, DuplexStream};
use tokio_tungstenite::tungstenite::protocol::Role;

const PERIOD: Duration = Duration::from_millis(100);
type Events = mpsc::Receiver<(u64, u64, SocketEvent)>;
type Peer = WebSocketStream<DuplexStream>;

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

// 双向内存流通过真实 WebSocket 编解码，不需要账号或外部服务器。
async fn start() -> (Peer, Events) {
    let (local, remote) = duplex(8192);
    let client = WebSocketStream::from_raw_socket(local, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(remote, Role::Server, None).await;
    let (mut session, events) = mock_session();
    tokio::spawn(async move {
        let result = session.exchange(client, 12, "mock-key", PERIOD).await;
        session.finish(0, result).await;
    });
    let auth = recv(&mut server).await.into_data();
    assert_eq!(&auth[8..12], &7u32.to_be_bytes());
    let data: Value = serde_json::from_slice(&auth[16..]).unwrap();
    assert_eq!(data["roomid"], 31368705);
    assert_eq!(data["key"], "mock-key");
    (server, events)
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

#[tokio::test]
async fn auth_precedes_heartbeat_and_last_lottery_precedes_close() {
    let (mut peer, mut events) = start().await;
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

#[tokio::test]
async fn ordinary_messages_do_not_hide_missing_heartbeat_replies() {
    let (mut peer, mut events) = start().await;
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

#[tokio::test]
async fn rejected_auth_never_reports_connected_or_exposes_server_text() {
    let (mut peer, mut events) = start().await;
    peer.send(packet(8, br#"{"code":-101,"message":"mock-key"}"#))
        .await
        .unwrap();
    let SocketEvent::Closed(retry, Some(error)) = event(&mut events).await else {
        panic!()
    };
    assert!(error.contains("-101") && !error.contains("mock-key"));
    assert_eq!(retry.delay, 30);
    assert!(events.is_empty());
}

#[test]
fn reset_is_reported_once_and_retry_rotates_only_among_trusted_hosts() {
    let (session, _) = mock_session();
    let error = WsError::Io(io::Error::from_raw_os_error(10054));
    let SocketEvent::Closed(retry, reason) = session.closed(0, Err(error.into())) else {
        panic!()
    };
    let view = Arc::new(Mutex::new(crate::model::View::default()));
    retry.report(&view, 31368705, reason);
    let state = view.lock().unwrap();
    assert_eq!(state.logs.len(), 1);
    let log = &state.logs[0];
    assert_eq!(log.event, LogEvent::Always);
    assert_eq!(log.matches("10054").count(), 1);
    assert!(log.contains("弹幕接收") && log.contains("3 秒后") && log.contains("继续轮询"));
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

#[test]
fn rapid_resets_back_off_until_heartbeat_is_stable() {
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
