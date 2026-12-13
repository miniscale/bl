//! 每个任务只建立一次连接，重试交回房间调度器，继续遵守连接上限和 HTTP 限速。
use crate::{
    api::{num, text, Api},
    codec,
    logging::LogEvent,
    model::Shared,
};
use anyhow::{bail, ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
    time::{sleep_until, timeout, Instant},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{
        client::IntoClientRequest, protocol::WebSocketConfig, Error as WsError, Message,
    },
    WebSocketStream,
};

const IO_TIMEOUT: Duration = Duration::from_secs(15);
const HEARTBEAT: Duration = Duration::from_secs(30);

pub(super) enum SocketEvent {
    Open,
    Lottery(Value),
    Closed(SocketRetry, Option<String>),
}

type Sender = mpsc::Sender<(u64, u64, SocketEvent)>;

pub(super) struct SocketRetry {
    due: Instant,
    delay: u64,
    last_url: Option<String>,
}

impl SocketRetry {
    fn new(delay: u64, last_url: Option<String>) -> Self {
        Self {
            due: Instant::now() + Duration::from_secs(delay),
            delay,
            last_url,
        }
    }

    pub(super) fn ready(&self) -> bool {
        Instant::now() >= self.due
    }

    pub(super) fn report(&self, view: &Shared, room: u64, reason: Option<String>) {
        let (event, description) = match reason {
            Some(error) => (LogEvent::Always, error),
            None => (LogEvent::Room, "弹幕连接已关闭".into()),
        };
        super::event_log(
            view,
            event,
            format!(
                "房间 {room} {description}，{}后安排重连，期间继续轮询",
                crate::duration_format::format_seconds(self.delay)
            ),
        );
    }
}

impl Default for SocketRetry {
    fn default() -> Self {
        Self::new(30, None)
    }
}

// 只使用本次接口返回的可信节点。按上次实际地址轮换，避免列表重新排序时重复选中故障节点。
fn choose_url(info: &Value, last: Option<&str>) -> Result<String> {
    let hosts = info["host_list"].as_array().context("弹幕服务器列表缺失")?;
    let mut urls = Vec::new();
    for host in hosts {
        let name = text(&host["host"]).to_ascii_lowercase();
        if !name.ends_with(".bilibili.com")
            || name.len() > 253
            || !name.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            continue;
        }
        let port = match num(&host["wss_port"]) {
            0 if host["wss_port"].is_null() || host["wss_port"] == 0 => 443,
            n @ 443..=65535 => n,
            _ => continue,
        };
        let url = format!("wss://{name}:{port}/sub");
        if !urls.contains(&url) {
            urls.push(url);
            if urls.len() == 16 {
                break;
            }
        }
    }
    ensure!(!urls.is_empty(), "没有可用的可信弹幕服务器");
    let index = urls
        .iter()
        .position(|url| Some(url.as_str()) == last)
        .map_or(0, |i| (i + 1) % urls.len());
    Ok(urls.swap_remove(index))
}

struct Session {
    room: u64,
    generation: u64,
    sender: Sender,
    url: Option<String>,
    opened: Option<Instant>,
    last_reply: Option<Instant>,
    stage: &'static str,
}

impl Session {
    fn emit(&self, event: SocketEvent) -> Result<()> {
        self.sender
            .try_send((self.room, self.generation, event))
            .map_err(|_| anyhow::anyhow!("弹幕事件队列已满或关闭"))
    }

    async fn connect(&mut self, api: &Api, uid: u64) -> Result<()> {
        let info = api.danmu_info(self.room).await?;
        let key = text(&info["token"]);
        ensure!(!key.is_empty(), "缺少弹幕认证信息");
        let url = choose_url(&info, self.url.as_deref())?;
        let mut request = url.as_str().into_client_request()?;
        request
            .headers_mut()
            .insert("Origin", "https://live.bilibili.com".parse()?);
        self.url = Some(url);
        self.stage = "弹幕握手";
        let limits = WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .write_buffer_size(16 * 1024)
            .max_write_buffer_size(128 * 1024)
            .max_message_size(Some(4 * 1024 * 1024))
            .max_frame_size(Some(1024 * 1024));
        let (ws, _) = timeout(
            IO_TIMEOUT,
            connect_async_with_config(request, Some(limits), false),
        )
        .await??;
        self.exchange(ws, uid, key, HEARTBEAT).await
    }

    async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        mut ws: WebSocketStream<S>,
        uid: u64,
        key: &str,
        period: Duration,
    ) -> Result<()> {
        self.stage = "弹幕认证";
        let auth =
            json!({"uid":uid,"roomid":self.room,"protover":2,"platform":"web","type":2,"key":key});
        let packet = codec::encode(7, auth.to_string().as_bytes());
        timeout(IO_TIMEOUT, ws.send(Message::Binary(packet.into()))).await??;
        let mut deadline = Instant::now() + IO_TIMEOUT;
        let mut probe_start = None;
        loop {
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    let Some(start) = probe_start else { bail!("等待认证回复超时"); };
                    let time = Instant::now();
                    // 休眠后只探测一次，不追发错过的心跳，也不给普通弹幕续期。
                    if time.duration_since(deadline) > period {
                        probe_start = Some(time);
                    } else if time.duration_since(start) >= period * 3 {
                        bail!("心跳回复超时");
                    }
                    self.stage = "弹幕心跳发送";
                    timeout(IO_TIMEOUT, ws.send(Message::Binary(codec::encode(2, b"{}").into()))).await??;
                    self.stage = "弹幕接收";
                    deadline = time + period;
                }
                next = ws.next() => {
                    let bytes = match next.transpose()? {
                        Some(Message::Binary(bytes)) => bytes,
                        Some(Message::Close(_)) | None => {
                            ensure!(self.opened.is_some(), "认证完成前连接关闭");
                            return Ok(());
                        }
                        _ => continue,
                    };
                    for (op, value) in codec::decode(&bytes)? {
                        match op {
                            8 => {
                                let code = value["code"].as_i64().context("认证回复缺少有效状态码")?;
                                ensure!(code == 0, "认证被拒绝（代码 {code}）");
                                if self.opened.is_some() { continue; }
                                let time = Instant::now();
                                self.opened = Some(time);
                                probe_start = Some(time);
                                deadline = time + period;
                                self.emit(SocketEvent::Open)?;
                                self.stage = "弹幕接收";
                            }
                            3 if self.opened.is_some() => {
                                self.last_reply = Some(Instant::now());
                                probe_start = self.last_reply;
                            }
                            5 if self.opened.is_some() => self.emit(SocketEvent::Lottery(value))?,
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    fn closed(self, previous_delay: u64, result: Result<()>) -> SocketEvent {
        // 认证成功但一直收不到心跳回复也需要退避。连续运行三个周期后收到心跳才清零。
        let stable = self
            .opened
            .zip(self.last_reply)
            .is_some_and(|(start, ack)| ack.duration_since(start) >= HEARTBEAT * 3);
        let delay = if stable { 0 } else { previous_delay * 2 };
        let transient = match &result {
            Ok(()) => true,
            Err(e) => {
                e.is::<tokio::time::error::Elapsed>()
                    || self.opened.is_some()
                    || matches!(
                        e.downcast_ref::<WsError>(),
                        Some(WsError::Io(_) | WsError::ConnectionClosed)
                    )
            }
        };
        let retry = SocketRetry::new(delay.clamp(if transient { 3 } else { 30 }, 60), self.url);
        let reason = result.err().map(|e| {
            let io_error = e
                .chain()
                .find_map(|cause| cause.downcast_ref::<io::Error>());
            let detail = match io_error {
                Some(io) if io.raw_os_error() == Some(10054) => "连接被重置（10054）".into(),
                Some(io) if io.kind() == io::ErrorKind::ConnectionReset => "连接被重置".into(),
                Some(io) => io.to_string(),
                None if e.is::<tokio::time::error::Elapsed>() => "操作超时".into(),
                None => e.to_string(),
            };
            format!("{}失败：{detail}", self.stage)
        });
        SocketEvent::Closed(retry, reason)
    }

    async fn finish(self, previous_delay: u64, result: Result<()>) {
        let (room, generation, sender) = (self.room, self.generation, self.sender.clone());
        let event = self.closed(previous_delay, result);
        let _ = sender.send((room, generation, event)).await;
    }
}

pub(super) async fn run(
    api: Api,
    uid: u64,
    room: u64,
    generation: u64,
    sender: Sender,
    retry: Option<SocketRetry>,
) {
    let delay = retry.as_ref().map_or(0, |retry| retry.delay);
    let mut session = Session {
        room,
        generation,
        sender,
        url: retry.and_then(|retry| retry.last_url),
        opened: None,
        last_reply: None,
        stage: "弹幕连接准备",
    };
    let result = session.connect(&api, uid).await;
    session.finish(delay, result).await;
}

#[cfg(test)]
#[path = "room_socket_tests.rs"]
mod tests;
