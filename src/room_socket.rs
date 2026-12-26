//! 一个任务只尝试一次弹幕连接，按顺序向房间调度器报告认证成功、抽奖消息和关闭事件。
//! 调度器根据直播状态、连接额度和重试时间决定何时再连。节点查询走监控 HTTP 队列，
//! 握手前另查共享冷却状态，已建立连接的心跳按本地单调时钟独立计时。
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
use super::connectivity::Pulse;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
    time::{sleep_until, timeout, Instant},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{
        client::IntoClientRequest, http::{header::{ORIGIN, USER_AGENT}, Request},
        protocol::WebSocketConfig, Error as WsError, Message,
    },
    WebSocketStream,
};

const IO_TIMEOUT: Duration = Duration::from_secs(15);
const HEARTBEAT: Duration = Duration::from_secs(30);

fn handshake_request(url: &str) -> Result<Request<()>> {
    let mut request = url.into_client_request()?;
    let headers = request.headers_mut();
    headers.insert(ORIGIN, "https://live.bilibili.com".parse()?);
    headers.insert(USER_AGENT, concat!("BiliLotteryRust/", env!("CARGO_PKG_VERSION")).parse()?);
    Ok(request)
}

/// `Open` 表示已通过认证。`Closed` 总是携带重试计划，正常关闭时没有错误说明。
pub(super) enum SocketEvent {
    Open,
    Lottery(Value),
    Closed(SocketRetry, Option<String>),
}

// 同一规范房间重连后，旧连接尾部的消息可能仍在队列中。第二项是本次连接的代次。
type Sender = mpsc::Sender<(u64, u64, SocketEvent)>;

/// 到期时刻在生成关闭事件时确定。调度器取出事件并写日志时无需重新开始倒计时。
/// delay 保留本次等待秒数，供下一次失败计算退避。last_url 用于在新节点列表中轮换。
pub(super) struct SocketRetry {
    due: Instant,
    retry_at: u64,
    delay: u64,
    last_url: Option<String>,
}

impl SocketRetry {
    fn new(delay: u64, last_url: Option<String>) -> Self {
        Self {
            due: Instant::now() + Duration::from_secs(delay),
            retry_at: crate::model::now().saturating_add(delay),
            delay,
            last_url,
        }
    }

    pub(super) fn ready(&self) -> bool {
        Instant::now() >= self.due
    }

    pub(super) fn retry_at(&self) -> Option<u64> {
        (!self.ready()).then_some(self.retry_at)
    }

    pub(super) fn report(&self, view: &Shared, room: u64, reason: Option<String>) {
        let (event, description) = match reason {
            Some(error) => (LogEvent::Always, error),
            None => (LogEvent::Room, "弹幕连接已关闭".into()),
        };
        super::room_log(
            view,
            event,
            room,
            "",
            format_args!(
                "{description}，{}后安排重连，期间继续轮询",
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

// 只在本次返回的可用地址中选择。去重后最多保留 16 个，按上次地址在新列表中的位置
// 循环取下一个。首次连接或旧地址已消失时从第一个开始，单节点则仍会选中原地址。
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
        // 域名先逐段校验后才拼 URL，避免路径或凭据混入。端口缺省和数值零用 443，其余只收 443 至 65535。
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

// 只保存一次连接的状态。url 供下一次轮换，opened 与 last_reply 判定是否稳定，stage 提供失败上下文。
// 认证密钥仅在连接调用中使用，不随重试计划或调度事件保存。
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
    // 发送连接就绪和抽奖事件时若队列已满，就结束本次连接，避免等队列时停发心跳。
    // 关闭事件在 finish 中单独等待容量，供调度器回收该连接占用的额度。
    fn emit(&self, event: SocketEvent) -> Result<()> {
        self.sender
            .try_send((self.room, self.generation, event))
            .map_err(|_| anyhow::anyhow!("弹幕事件队列已满或关闭"))
    }

    async fn connect(&mut self, api: &Api, uid: u64, pulse: &Pulse) -> Result<()> {
        let info = api.danmu_info(self.room).await?;
        let key = text(&info["token"]);
        ensure!(!key.is_empty(), "缺少弹幕认证信息");
        let url = choose_url(&info, self.url.as_deref())?;
        let request = handshake_request(&url)?;
        self.url = Some(url);
        self.stage = "弹幕握手";
        let limits = WebSocketConfig::default()
            .read_buffer_size(16 * 1024)
            .write_buffer_size(16 * 1024)
            .max_write_buffer_size(128 * 1024)
            .max_message_size(Some(4 * 1024 * 1024))
            .max_frame_size(Some(1024 * 1024));
        // 取节点到发起握手之间，其他任务也可能启动冷却。握手本身收到限流响应时也通知它们。
        ensure!(api.cooldown_seconds() == 0, crate::api::CooldownActive);
        ensure!(!api.expired() && !api.login_unverified(), "等待核验登录状态");
        let (ws, _) = timeout(
            IO_TIMEOUT,
            connect_async_with_config(request, Some(limits), false),
        )
        .await?.inspect_err(|error| {
            if matches!(error, WsError::Http(reply) if matches!(reply.status().as_u16(), 412 | 429)) {
                api.start_shared_cooldown();
            }
        })?;
        self.exchange_observed(ws, uid, key, HEARTBEAT, api, pulse).await
    }

    #[cfg(test)]
    async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self, ws: WebSocketStream<S>, uid: u64, key: &str, period: Duration, api: &Api,
    ) -> Result<()> {
        self.exchange_observed(ws, uid, key, period, api, &Pulse::default()).await
    }

    async fn exchange_observed<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        mut ws: WebSocketStream<S>,
        uid: u64,
        key: &str,
        period: Duration,
        api: &Api,
        pulse: &Pulse,
    ) -> Result<()> {
        self.stage = "弹幕认证";
        let auth =
            json!({"uid":uid,"roomid":self.room,"protover":2,"platform":"web","type":2,"key":key});
        let packet = codec::encode(7, auth.to_string().as_bytes());
        timeout(IO_TIMEOUT, ws.send(Message::Binary(packet.into()))).await??;
        // 认证前等待一次回复。认证通过后 deadline 改为下一次心跳时刻，probe_start 则记录
        // 当前存活探测的起点。收到心跳回复会刷新探测起点，同时保留原有发送节奏。
        let mut deadline = Instant::now() + IO_TIMEOUT;
        let mut probe_start = None;
        loop {
            // 定时器和收包同时就绪时先检查超时，防止连续到达的消息挤占心跳。
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    let Some(start) = probe_start else { bail!("等待认证回复超时"); };
                    let time = Instant::now();
                    // 唤醒延迟超过一个周期时重新计时并只发一次探测，不补发错过的心跳。
                    // 正常调度下，连续三个周期没收到心跳回复就结束连接。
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
                    // 一帧可能包含多个协议包，严格按解码顺序处理。认证前的心跳和业务包不能产生就绪证据。
                    let decoded = codec::decode(&bytes)?;
                    if self.opened.is_some() && !bytes.is_empty() { pulse.message(); }
                    for (op, value) in decoded {
                        match op {
                            8 => {
                                let code = value["code"].as_i64().context("认证回复缺少有效状态码")?;
                                if code == -101 { api.request_login_check(); }
                                ensure!(code == 0, "认证被拒绝（代码 {code}）");
                                // 重复的成功回复不能再次上报打开事件，也不能重置存活计时。
                                if self.opened.is_some() { continue; }
                                let time = Instant::now();
                                self.opened = Some(time);
                                pulse.message();
                                probe_start = Some(time);
                                deadline = time + period;
                                self.emit(SocketEvent::Open)?;
                                self.stage = "弹幕接收";
                            }
                            3 if self.opened.is_some() => {
                                pulse.heartbeat();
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
        // 从认证成功到最后一次心跳回复至少跨过三个周期，才丢弃此前累积的退避。
        // 只比较这两个时刻，无需收到固定次数的回复。仅仅保持连接打开不算稳定。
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
        let error = result.as_ref().err();
        let io_error = error.and_then(|e| e.chain().find_map(|cause| cause.downcast_ref::<io::Error>()));
        // 仅对 WebSocket 自身的重置延长退避，节点 HTTP 查询仍沿用准备阶段的策略。
        let reset = error.is_some_and(|e| matches!(e.downcast_ref::<WsError>(), Some(WsError::Io(io))
            if io.raw_os_error() == Some(10054) || io.kind() == io::ErrorKind::ConnectionReset));
        let delay = if reset { delay.clamp(8, 120) } else { delay.clamp(if transient { 3 } else { 30 }, 60) };
        let retry = SocketRetry::new(delay, self.url);
        let reason = error.map(|e| {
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
        // 关闭与此前的业务消息使用同一发送端，保持先后顺序。接收端已退出时无需再次报告。
        let (room, generation, sender) = (self.room, self.generation, self.sender.clone());
        let event = self.closed(previous_delay, result);
        let _ = sender.send((room, generation, event)).await;
    }
}

// 本层只执行一次连接并报告关闭，不自行循环重试。是否仍监控、代次是否有效和何时重连都由调度器决定。
pub(super) async fn run(
    api: Api,
    uid: u64,
    room: u64,
    generation: u64,
    sender: Sender,
    retry: Option<SocketRetry>,
    pulse: std::sync::Arc<Pulse>,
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
    let result = session.connect(&api, uid, &pulse).await;
    session.finish(delay, result).await;
}

#[cfg(test)]
#[path = "room_socket_tests.rs"]
mod tests;
