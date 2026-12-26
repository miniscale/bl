//! 官方 HTTP 请求的排队、发送、响应分类和冷却管理。
//!
//! 监控和勋章各有请求队列、间隔和签名缓存。同一账号客户端共享冷却状态和短期只读结果。
//! 停止信号可以取消查询。已进入发送阶段的写请求继续等待响应或报错，不自动重试。
use crate::{logging::{LogEvent, RequestKind, RequestLookup}, model::{now, Shared, StreamEvent, StreamTimes}};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::{collections::{BTreeMap, HashMap}, sync::{Arc, Mutex as StdMutex, atomic::{AtomicBool, AtomicU64, Ordering}}, time::{Duration, Instant}};
use tokio::sync::Mutex;

pub const LIVE: &str = "https://api.live.bilibili.com";
pub const MAIN: &str = "https://api.bilibili.com";
const TRACE: &str = "https://live-trace.bilibili.com";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/99.0.4844.84 Safari/537.36 HBPC/12.1.4.300";
const NAV: &str = "/x/web-interface/nav";
const BUVID3: &str = "/x/frontend/finger/spi";
const MEDAL_LIKE: &str = "/xlive/app-ucenter/v1/like_info_v3/like/likeReportV3";
const ONLINE_GOLD_RANK: &str = "/xlive/general-interface/v1/rank/getOnlineGoldRank";
pub(crate) const MAX_MEDAL_CLICKS: u64 = 300;
const ANCHOR_JOIN: &str = "/xlive/lottery-interface/v1/Anchor/Join";
const RED_DRAW: &str = "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketDraw";
const FOLLOW_SENDER: &str = "/xlive/lottery-interface/v1/popularityRedPocket/FollowSender";
const AWARD_RECORD: &str = "/xlive/lottery-interface/v1/Anchor/AwardRecord";

/// 仅在收到完整的参与业务响应且状态码明确拒绝时构造。传输异常仍需防重。
#[derive(Debug)]
pub struct JoinRejected(pub String);
impl std::fmt::Display for JoinRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for JoinRejected {}

// 关注和取关共用关系写接口。只有完整业务响应明确拒绝时才用此类型，回执未知则保留原始错误分类。
#[derive(Debug)]
pub(crate) struct FollowRejected(String);
impl std::fmt::Display for FollowRejected {
    fn fmt(&self, f:&mut std::fmt::Formatter<'_>)->std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for FollowRejected {}

/// 本地条件取消，供参与日志按类型分类。网络、风控和数据异常不属于普通取消。
#[derive(Debug)]
pub(crate) struct LocalCancellation(pub &'static str);
impl std::fmt::Display for LocalCancellation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.0) }
}
impl std::error::Error for LocalCancellation {}

/// 请求尚未发送就被共享冷却拦下，区别于真正触发冷却的服务端响应。
#[derive(Debug)]
pub(crate) struct CooldownActive;
impl std::fmt::Display for CooldownActive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("接口风控冷却中，稍后自动恢复")
    }
}
impl std::error::Error for CooldownActive {}

/// 勋章写入收到明确拒绝。未收到完整的业务结果时不能据此推断写入失败。
#[derive(Debug)]
pub(crate) struct MedalRejected(String);
impl std::fmt::Display for MedalRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for MedalRejected {}

/// 传输失败只保留白名单分类；不格式化 reqwest 的原始错误，避免 URL、查询串或响应内容进入日志。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportClass { Timeout, Dns, Connect, Request, Body, Decode, Builder, Other }
impl TransportClass {
    // reqwest 的稳定谓词可能重叠（如连接超时、正文超时）；优先报告更具体的分类。
    fn from_predicates(timeout: bool, dns: bool, connect: bool, builder: bool, decode: bool, body: bool, request: bool) -> Self {
        if timeout { Self::Timeout }
        else if dns { Self::Dns }
        else if connect { Self::Connect }
        else if builder { Self::Builder }
        else if decode { Self::Decode }
        else if body { Self::Body }
        else if request { Self::Request }
        else { Self::Other }
    }
    fn classify(error: &reqwest::Error) -> Self {
        Self::from_predicates(error.is_timeout(), error.is_dns(), error.is_connect(), error.is_builder(),
            error.is_decode(), error.is_body(), error.is_request())
    }
    fn classify_chunk(error: &reqwest::Error) -> Self {
        // Response::chunk 将底层帧错误统一包装为 Decode；字节读取阶段应归为正文失败，超时等更具体分类保持不变。
        match Self::classify(error) {
            Self::Decode => Self::Body,
            class => class,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Timeout => "请求超时",
            Self::Dns => "域名解析失败",
            Self::Connect => "连接或TLS握手失败",
            Self::Request => "协议或发送中断",
            Self::Body => "响应正文读取失败",
            Self::Decode => "响应解码失败",
            Self::Builder => "请求构造失败",
            Self::Other => "其他传输失败",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransportFailure(TransportClass);
impl std::fmt::Display for TransportFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.0.label()) }
}
impl std::error::Error for TransportFailure {}
fn transport_error(class: TransportClass, message: &'static str) -> anyhow::Error {
    anyhow::Error::new(TransportFailure(class)).context(message)
}

// 业务码零代表成功。仅接受整数和去空白后可解析的十进制整数字符串，
// 不能像普通展示字段那样把缺失、布尔值或格式错误的内容回退为零。
fn business_code(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let raw = value.as_str()?.trim();
        let digits = raw.strip_prefix('-').unwrap_or(raw);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
        raw.parse().ok()
    })
}
// 编码同时决定读取或写入的取消边界。签名表单把已签名查询串留在 URL，业务参数仍放正文。
#[derive(Clone, Copy, PartialEq)]
enum Encoding<'a> { Query, Form, SignedForm(&'a str), Multipart }
/// 兼容接口中的非负整数及整数字符串；缺失或不可解析时返回零。
/// 不能用它将未知费用判成免费，费用校验应显式检查字段类型和值。
pub fn num(v: &Value) -> u64 { v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0) }
pub fn text(v: &Value) -> &str { v.as_str().unwrap_or("") }
/// 按分号拆分 Cookie，仅在首个等号处分隔，保留会话值内部可能存在的等号。
pub fn cookie_value<'a>(cookie: &'a str, key: &str) -> Option<&'a str> {
    cookie.split(';').filter_map(|s| s.trim().split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v)
}
fn valid_cookie_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= 8192
        && value.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b',' | b';' | b'\\'))
}
fn append_cookie(cookie: &str, key: &str, value: &str) -> Result<String> {
    ensure!(valid_cookie_value(value), "接口返回的Cookie格式异常");
    if cookie_value(cookie, key).is_some() { return Ok(cookie.to_owned()); }
    Ok(if cookie.trim().is_empty() { format!("{key}={value}") } else { format!("{cookie}; {key}={value}") })
}
/// 每条限速队列都用单调时钟记录上次放行时刻和下次最早放行时刻。
/// 排在队首的请求持锁等到放行，随即释放。等待服务器响应期间可以继续放行后续请求。
struct RequestGate {
    next: tokio::time::Instant,
    last: Option<tokio::time::Instant>,
}
/// 补查任务与它派生的请求共享开关检查和最近一次开始发送的本机 Unix 秒。
/// 零表示尚未尝试发送，调度器据此区分排队取消与已发送后失败。
#[derive(Clone)]
struct ResultCheck {
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    sent_at: Arc<AtomicU64>,
}

// 只保留勋章墙需要的字段，不共享原始响应。账号被替换时随基础客户端一起丢弃。
#[derive(Default)]
struct RecentReads {
    login: Option<(Instant, u64, String)>,
    room_revision: u64,
    rooms: HashMap<u64, RoomRead>,
    anchors: HashMap<u64, u64>,
}

// at 是本地观测时间，用于拒绝迟到覆盖和计算有效期，不用于推断服务端的开播时刻。
#[derive(Clone, Copy)]
pub(crate) struct RoomRead {
    pub room: u64,
    pub anchor: u64,
    pub live: u64,
    pub at: Instant,
}

/// 工作台与勋章墙共用一条观测序列，短号别名、重复轮询和墙复用监控结果不会重复入账。
/// 只在本次账号上下文保留基线，绝不用历史时间、缓存状态或平台 live_time 补出转换。
/// 与任务复用缓存分开，勋章墙的读数不能反向授权工作台或其他任务。
#[derive(Default)]
struct StreamJournal {
    state: StdMutex<StreamState>,
    writer: StdMutex<()>,
}
#[derive(Default)]
struct StreamState {
    by_room: HashMap<u64, (u64, Option<u64>, Instant)>,
    by_anchor: HashMap<u64, (u64, Instant)>,
    pending: Vec<StreamEvent>,
}
impl StreamState {
    fn observe(&mut self, room: u64, anchor: u64, live: Option<u64>, at: Instant, observed_at: u64) {
        if anchor == 0 || room == 0 { return; }
        let previous = self.by_room.get(&room).copied();
        let old_room = self.by_anchor.get(&anchor).copied();
        if previous.is_some_and(|(_, _, last)| last >= at)
            || old_room.is_some_and(|(_, last)| last >= at) { return; }
        if (self.by_room.len() >= 10000 && previous.is_none()) || (self.by_anchor.len() >= 10000 && old_room.is_none()) {
            self.by_room.clear();
            self.by_anchor.clear();
        }
        // 两侧各保留最近读数用于拒绝迟到响应。仅上一条观测在两侧仍互相匹配时才形成转换，
        // 任一侧换过身份后即使换回原房间，也必须重新建立基线。
        self.by_room.insert(room, (anchor, live, at));
        self.by_anchor.insert(anchor, (room, at));
        if let Some((old, status, last)) = previous {
            if old == anchor && old_room == Some((room, last)) && observed_at > 0 {
                if let Some(live) = StreamTimes::transition(status, live) {
                    self.pending.push(StreamEvent { seq: 0, room, anchor, live, observed_at });
                }
            }
        }
    }
}

pub(crate) const READ_TTL: Duration = Duration::from_secs(60);
/// 普通克隆沿用连接池和停止标志。跨运行时启动任务时用 `with_stop` 重新建立这两项。
#[derive(Clone)]
pub struct Api {
    client: reqwest::Client,
    cookie: Arc<str>,
    // buvid3/buvid4 由官方设备指纹接口按需获取。它们只在 MAIN/LIVE 请求中附加，避免发送到埋点域。
    buvid3: Arc<StdMutex<Option<String>>>,
    buvid4: Arc<StdMutex<Option<String>>>,
    buvid3_turn: Arc<Mutex<()>>,
    buvid3_saver: Arc<dyn Fn(&str) -> Result<()> + Send + Sync>,
    // 每次替换账号都会创建新的标记，旧任务的响应不能影响新会话。
    expired: Arc<AtomicBool>,
    login_check_requested: Arc<AtomicBool>,
    login_unverified: Arc<AtomicBool>,
    recent: Arc<std::sync::Mutex<RecentReads>>,
    streams: Arc<StreamJournal>,
    nav_turn: Arc<Mutex<()>>,
    gate: Arc<Mutex<RequestGate>>,
    // for_medals 将当前队列和间隔切到这两个共享对象，下一批勋章任务仍须遵守上批留下的间隔。
    medal_gate: Arc<Mutex<RequestGate>>,
    medal_gap: Arc<AtomicU64>,
    // 普通轮询先在组内按先来先服务的顺序排队，同一时间只有队首能去竞争发送时隙。
    poll_turn: Arc<Mutex<()>>,
    // 同源勋章批次共用弹幕发送锁。在此等待额外间隔时不占勋章 HTTP 队列。
    danmaku_return: Arc<Mutex<Option<tokio::time::Instant>>>,
    request_gap_ms: Arc<AtomicU64>,
    // 点赞间隔按值复制，运行中的批次保留原值。普通请求间隔则能在排队时更新。
    pub(crate) medal_like_gap_ms: u64,
    key: Arc<Mutex<Option<(u64, String)>>>,
    cooldown: Arc<AtomicU64>,
    // stop 终止当前任务；paused 仅暂停勋章批次，恢复后仍使用同一批次状态。
    stop: Arc<AtomicBool>,
    paused: Option<Arc<AtomicBool>>,
    deadline: Option<u64>,
    // 发送前再读最新业务策略，防止限速排队期间删除房间或关闭参与开关后仍写入。
    write_guard: Option<Arc<dyn Fn() -> Result<()> + Send + Sync>>,
    // 仅表示开始尝试发送 POST，不证明请求已到达服务端。
    write_started: Option<Arc<AtomicBool>>,
    logs: Option<Shared>,
    result_check: Option<ResultCheck>,
    #[cfg(test)]
    test_endpoint: Option<String>,
}
// 请求和诊断共用静态头；Cookie 只在发送时添加，表单类型与边界由 reqwest 设置。
fn api_headers(base: &str, post: bool, referer: &'static str) -> Vec<(&'static str, &'static str)> {
    let mut headers = vec![("Referer", referer), ("DNT", "1")];
    if base == TRACE {
        // 保持已有心跳请求不变。
        headers.extend([
            ("sec-ch-ua", r#"" Not A;Brand";v="99", "Chromium";v="99""#),
            ("sec-ch-ua-mobile", "?0"), ("sec-ch-ua-platform", r#""Windows""#),
        ]);
    } else {
        headers.extend([("Accept", "application/json, text/plain, */*"), ("Accept-Language", "zh-CN,zh;q=0.9")]);
        if post { headers.push(("Origin", referer.trim_end_matches('/'))); }
    }
    headers
}

impl Api {
    pub(crate) fn client_builder() -> reqwest::ClientBuilder {
        // 禁止重定向和自动重试，避免凭据发送到重定向目标或重复提交写操作。
        reqwest::Client::builder().timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(8))
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none()).retry(reqwest::retry::never())
            .pool_max_idle_per_host(2)
    }
    // 每个基础客户端对应一份账号上下文。共享项在这里新建，后续派生任务只能在同账号内复用。
    pub fn new(cookie: String, stop: Arc<AtomicBool>) -> Result<Self> {
        ensure!(!cookie.contains(['\r', '\n']), "Cookie含非法换行");
        ensure!(cookie_value(&cookie, "buvid3").is_none_or(valid_cookie_value), "buvid3 Cookie格式异常");
        ensure!(cookie_value(&cookie, "buvid4").is_none_or(valid_cookie_value), "buvid4 Cookie格式异常");
        let client = Self::client_builder().build()?;
        let saved_buvid3 = cookie_value(&cookie, "buvid3").map(str::to_owned);
        let saved_buvid4 = cookie_value(&cookie, "buvid4").map(str::to_owned);
        Ok(Self { client, cookie: cookie.into(), buvid3: Arc::new(StdMutex::new(saved_buvid3)), buvid4: Arc::new(StdMutex::new(saved_buvid4)), buvid3_turn: Default::default(),
            buvid3_saver: Arc::new(|_| Ok(())), expired: Default::default(), gate: Arc::new(Mutex::new(RequestGate { next: tokio::time::Instant::now(), last: None })),
            medal_gate: Arc::new(Mutex::new(RequestGate { next: tokio::time::Instant::now(), last: None })),
            medal_gap: Arc::new(AtomicU64::new(crate::model::DEFAULT_MEDAL_REQUEST_GAP_MS)),
            poll_turn: Default::default(), recent: Default::default(), streams: Default::default(), nav_turn: Default::default(),
            login_check_requested: Default::default(), login_unverified: Default::default(),
            request_gap_ms: Arc::new(AtomicU64::new(crate::model::MIN_REQUEST_GAP_MS)), key: Arc::new(Mutex::new(None)), cooldown: Arc::new(AtomicU64::new(0)), stop, paused: None, deadline: None, write_guard: None, write_started: None,
            medal_like_gap_ms: crate::model::DEFAULT_LIKE_GAP_MS,
            danmaku_return: Default::default(),
            logs: None, result_check: None,
            #[cfg(test)] test_endpoint: None })
    }
    pub fn with_logs(mut self, logs: Shared) -> Self { self.logs = Some(logs); self }
    // 天选发现与开奖使用同一接口，按调用目的分类，不从请求参数推断。
    pub fn for_result_check(mut self, enabled: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.result_check = Some(ResultCheck { enabled: Arc::new(enabled), sent_at: Arc::new(AtomicU64::new(0)) });
        self
    }
    pub fn result_sent_at(&self) -> Option<u64> {
        self.result_check.as_ref().map(|check| check.sent_at.load(Ordering::Relaxed)).filter(|&t| t != 0)
    }
    fn diagnostic(&self, request: crate::logging::RequestInfo, event: LogEvent, template: Option<&str>, message: impl FnOnce(&crate::model::Config) -> String) {
        if let Some(view) = &self.logs {
            let template = template.map(Arc::<str>::from);
            view.lock().unwrap().event_with_request_template(event, Some(request), template, message);
        }
    }
    fn cookie_header(&self, base: &str) -> String {
        let cookie = self.cookie.as_ref();
        if base == TRACE {
            return cookie.split(';').map(str::trim).filter(|part| {
                part.split_once('=').is_none_or(|(key, _)| !matches!(key, "buvid3" | "buvid4"))
            }).collect::<Vec<_>>().join("; ");
        }
        if !matches!(base, MAIN | LIVE) {
            return cookie.to_owned();
        }
        let mut header = cookie.to_owned();
        for (key, state) in [("buvid3", &self.buvid3), ("buvid4", &self.buvid4)] {
            if cookie_value(&header, key).is_none() {
                if let Some(value) = state.lock().unwrap().as_ref() {
                    if header.is_empty() { header = format!("{key}={value}"); }
                    else { header.push_str(&format!("; {key}={value}")); }
                }
            }
        }
        header
    }
    async fn ensure_buvid3(&self) -> Result<()> {
        if self.buvid3.lock().unwrap().is_some() && self.buvid4.lock().unwrap().is_some() { return Ok(()); }
        let _turn = self.guarded_lock(&self.buvid3_turn).await?;
        if self.buvid3.lock().unwrap().is_some() && self.buvid4.lock().unwrap().is_some() { return Ok(()); }
        let data = self.get(MAIN, BUVID3, &[]).await?;
        let value3 = data["b_3"].as_str().context("官方设备指纹响应缺少buvid3")?;
        let value4 = data["b_4"].as_str().context("官方设备指纹响应缺少buvid4")?;
        ensure!(valid_cookie_value(value3) && valid_cookie_value(value4), "官方设备指纹响应无效");
        let updated = append_cookie(self.cookie.as_ref(), "buvid3", value3)?;
        let updated = append_cookie(&updated, "buvid4", value4)?;
        let saved_buvid3 = cookie_value(&updated, "buvid3").map(str::to_owned);
        let saved_buvid4 = cookie_value(&updated, "buvid4").map(str::to_owned);
        let saver = self.buvid3_saver.clone();
        tokio::task::spawn_blocking(move || saver(&updated)).await
            .context("保存设备指纹任务失败")?.context("保存设备指纹失败")?;
        *self.buvid3.lock().unwrap() = saved_buvid3;
        *self.buvid4.lock().unwrap() = saved_buvid4;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn with_test_endpoint(mut self, endpoint:String)->Self {
        self.client=Self::client_builder().no_proxy().build().unwrap();
        self.test_endpoint=Some(endpoint);self.request_gap_ms.store(1,Ordering::Relaxed);
        self.medal_gap.store(1,Ordering::Relaxed);self
    }
    pub(crate) fn with_buvid3_saver(mut self, saver: impl Fn(&str) -> Result<()> + Send + Sync + 'static) -> Self {
        self.buvid3_saver = Arc::new(saver); self
    }
    /// 设置本机 Unix 秒截止时间。排队时到达该秒就取消，已发送的请求不再受这个时间限制。
    pub fn before(&self, end: u64) -> Self { let mut copy = self.clone(); copy.deadline = Some(end); copy }
    /// 独立任务重建连接池，避免一个运行时关闭时破坏另一个运行时的在途响应。
    /// 沿用当前限速队列和共享冷却，清除旧任务的暂停、截止、写入检查、发送标记和补查状态。
    pub fn with_stop(&self, stop: Arc<AtomicBool>) -> Result<Self> {
        let builder = Self::client_builder();
        #[cfg(test)]
        let builder = if self.test_endpoint.is_some() { builder.no_proxy() } else { builder };
        let mut copy = self.clone(); copy.stop = stop; copy.paused = None;
        copy.client = builder.build()?;
        copy.deadline = None; copy.write_guard = None; copy.write_started = None; copy.result_check = None; Ok(copy)
    }
    /// 勋章批次单独排队和更新缓存，仍会响应监控请求触发的冷却，反向亦然。
    pub(crate) fn for_medals(&self, stop: Arc<AtomicBool>) -> Result<Self> {
        let mut api = self.with_stop(stop)?;
        api.gate = self.medal_gate.clone();
        api.request_gap_ms = self.medal_gap.clone();
        // 监控签名可能持锁等待网络，不能阻塞勋章登录核验。
        api.key = Default::default();
        api.poll_turn = Default::default();
        Ok(api)
    }
    pub(crate) fn set_medal_gap_ms(&self, gap: u64) {
        self.medal_gap.store(crate::model::medal_request_gap_ms(gap), Ordering::Relaxed);
    }
    pub fn with_pause(&self, paused: Arc<AtomicBool>) -> Self {
        let mut copy = self.clone(); copy.paused = Some(paused); copy
    }
    pub fn with_write_guard(&self, guard: Arc<dyn Fn() -> Result<()> + Send + Sync>) -> Self {
        let mut copy = self.clone(); copy.write_guard = Some(guard); copy
    }
    // 在已有策略后追加检查。若前面的检查已拒绝写入，就不会执行后续动作或记录时间。
    pub(crate) fn with_additional_write_guard(&self, guard: Arc<dyn Fn() -> Result<()> + Send + Sync>) -> Self {
        let previous = self.write_guard.clone();
        self.with_write_guard(Arc::new(move || {
            if let Some(check) = &previous { check()?; }
            guard()
        }))
    }
    // 由调用方为一次写入准备标记。附带这个标记的副本只在尝试发送 POST 时置位，
    // 此前的 GET、排队和发送前检查都不会置位。
    pub fn with_write_started(&self, started: Arc<AtomicBool>) -> Self {
        let mut copy = self.clone(); copy.write_started = Some(started); copy
    }
    // 本地停止和截止先检查，再核对登录状态，最后执行调用方的实时业务守卫；都通过才可尝试 POST。
    fn check_write(&self) -> Result<()> {
        self.guard()?;
        ensure!(!self.expired(), LocalCancellation("登录已失效，请重新登录"));
        ensure!(!self.login_unverified.load(Ordering::Acquire), LocalCancellation("登录异常，请检查登录状态"));
        if let Some(guard) = &self.write_guard { guard()?; }
        Ok(())
    }
    /// 只用于查找当前账号的本地展示缓存。网络请求仍以登录接口校验的 UID 为准。
    pub(crate) fn local_medal_uid(&self) -> Option<u64> {
        cookie_value(&self.cookie, "DedeUserID")?.parse::<u64>().ok().filter(|&uid| uid > 0)
    }
    pub fn check_uid(&self, uid: u64) -> Result<()> {
        if let Some(value) = cookie_value(&self.cookie, "DedeUserID") {
            ensure!(value.parse::<u64>().ok() == Some(uid), "Cookie账号与登录接口不一致");
        }
        Ok(())
    }
    pub(crate) fn cooldown_seconds(&self) -> u64 {
        self.cooldown.load(Ordering::Relaxed).saturating_sub(now())
    }
    // 多个请求可能同时报告限流。用较晚的 Unix 秒截止时间，避免覆盖另一任务已延长的冷却。
    pub(crate) fn start_shared_cooldown(&self) {
        self.cooldown.fetch_max(now() + 300, Ordering::Relaxed);
    }
    #[cfg(test)]
    pub(crate) fn set_test_cooldown_until(&self, until: u64) {
        self.cooldown.store(until, Ordering::Relaxed);
    }
    /// 停止、风控及固定截止时间均在排队和发送前重复检查。
    fn guard(&self) -> Result<()> {
        ensure!(!self.stop.load(Ordering::Relaxed), LocalCancellation("监控已暂停，取消未发送的请求"));
        if let Some(check) = &self.result_check {
            ensure!((check.enabled)(), LocalCancellation("后台补查已关闭，取消未发送的请求"));
        }
        ensure!(self.cooldown_seconds() == 0, CooldownActive);
        ensure!(self.deadline.is_none_or(|end| now() < end), LocalCancellation("抽奖已结束，取消请求"));
        Ok(())
    }
    // 进入发送阶段后，查询只监听本任务的停止信号。补查开关和共享冷却控制后续请求的准入。
    async fn cancelled(&self) {
        while !self.stop.load(Ordering::Relaxed) { tokio::time::sleep(Duration::from_millis(100)).await; }
    }
    async fn guarded_lock<'a, T>(&self, mutex: &'a Mutex<T>) -> Result<tokio::sync::MutexGuard<'a, T>> {
        // 保留同一个锁等待对象，在周期性检查停止和截止时间时不丢失先进先出的排队位置。
        let lock = mutex.lock(); tokio::pin!(lock);
        loop {
            self.guard()?;
            tokio::select! {
                value = &mut lock => { self.guard()?; return Ok(value); }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }
    pub fn set_request_gap_ms(&self, gap: u64) {
        self.request_gap_ms.store(crate::model::request_gap_ms(gap), Ordering::Relaxed);
    }
    // 只有下列无截止时间、无暂停标志的普通查询要先排轮询队列。各次请求仍会独立发送。
    // 补查和写入直接排当前限速队列，无需等所有房间都轮询一遍。
    async fn admit(&self, path: &str, kind: RequestKind) -> Result<()> {
        let poll = self.deadline.is_none() && self.paused.is_none() && matches!(kind, RequestKind::Poll)
            && matches!(path.rsplit('/').next(), Some("Check" | "RedPocketActiveList" | "getRoomBaseInfo" | "room_init"));
        let _turn = if poll { Some(self.guarded_lock(&self.poll_turn).await?) } else { None };
        self.pace().await
    }
    /// 为当前队列分配发送时隙。放行后才构造并最终检查请求，此后即使取消也不归还时隙。
    async fn pace(&self) -> Result<()> {
        loop {
            self.guard()?;
            while self.paused.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                self.guard()?;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let mut gate = self.guarded_lock(&self.gate).await?;
            loop {
                self.guard()?;
                // 勋章任务暂停时跳出内层循环释放当前队列锁，恢复后再排队。
                if self.paused.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed)) { break; }
                let gap = Duration::from_millis(self.request_gap_ms.load(Ordering::Relaxed));
                // 调大间隔立即延后等待中的请求；调小也不越过此前已保留的发送时刻。
                let due = gate.last.map(|last| gate.next.max(last + gap)).unwrap_or(gate.next);
                gate.next = due;
                let time = tokio::time::Instant::now();
                if time >= due {
                    gate.last = Some(time); gate.next = time + gap;
                    return Ok(());
                }
                let wake = due.min(time + Duration::from_millis(100));
                // 最长睡 100 毫秒就重新检查停止、截止和当前间隔，也可在时隙到达时提前醒来。
                tokio::time::sleep_until(wake).await;
            }
        }
    }
    pub async fn get(&self, base: &str, path: &str, params: &[(&str, String)]) -> Result<Value> {
        self.request(Encoding::Query, base, path, params).await
    }
    pub async fn post(&self, base: &str, path: &str, params: &[(&str, String)]) -> Result<Value> {
        ensure!(cookie_value(&self.cookie, "bili_jct").is_some_and(|s| !s.is_empty()), "缺少CSRF凭据，请重新登录");
        self.request(Encoding::Form, base, path, params).await
    }
    // 所有接口共用同一顺序。先按请求用途排队，再做发送前检查，取得完整正文后才判定业务结果。
    // 同一请求的各阶段日志用同一编号关联，排队时间与等待响应头的时间分别统计。
    async fn request(&self, encoding: Encoding<'_>, base: &str, path: &str, params: &[(&str, String)]) -> Result<Value> {
        let post = encoding != Encoding::Query;
        // 凭据请求只允许固定官方域名；埋点域仅开放所需的只读心跳路径。
        ensure!(([LIVE, MAIN].contains(&base) || base == TRACE && path == "/xlive/rdata-interface/v1/heartbeat/webHeartBeat" && !post) && path.starts_with('/'), "拒绝未知接口地址");
        if post { ensure!(cookie_value(&self.cookie, "bili_jct").is_some_and(|s| !s.is_empty()), "缺少CSRF凭据，请重新登录"); }
        let joining = post && matches!(path, ANCHOR_JOIN | RED_DRAW);
        let lottery_write = joining || post && matches!(path, FOLLOW_SENDER | "/x/relation/modify");
        let kind = if post { RequestKind::Write } else if self.result_check.is_some() { RequestKind::Result } else { RequestKind::Poll };
        let action = request_label(path, kind, params);
        static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
        let request = crate::logging::RequestInfo {
            id: NEXT_REQUEST.fetch_add(1, Ordering::Relaxed), kind, fields: params.len(),
            endpoint: diagnostic_endpoint(path),
            lookup: diagnostic_lookup(path, params),
            encoding: match encoding {
                Encoding::Query => "GET · 查询字符串",
                Encoding::Form => "POST · 表单",
                Encoding::SignedForm(_) => "POST · 签名查询串与表单",
                Encoding::Multipart => "POST · 分段表单",
            },
        };
        let queued = std::time::Instant::now();
        let admission = self.admit(path, kind).await;
        let wait = queued.elapsed().as_millis();
        if wait > 0 {
            self.diagnostic(request, LogEvent::Queue(kind), None, |_| format!("{action} · 排队 {wait} 毫秒 · {}", if admission.is_ok() { "已放行" } else { "已取消" }));
        }
        admission?;
        let mut p: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        if post {
            let csrf = cookie_value(&self.cookie, "bili_jct").unwrap_or("");
            p.push(("csrf".into(), csrf.into()));
            // 勋章点赞与其他写接口所需的表单字段不同，在构造请求时单独处理。
            if path != MEDAL_LIKE { p.push(("csrf_token".into(), csrf.into())); }
            if lottery_write { p.push(("visit_id".into(), String::new())); }
        }
        let url = format!("{base}{path}");
        #[cfg(test)]
        let url = self.test_endpoint.as_ref().map(|base|format!("{base}{path}")).unwrap_or(url);
        // 仅使用固定页面地址；普通 POST 的 Origin 与 Referer 同源。
        let referer = if matches!(path, MEDAL_LIKE | "/xlive/rdata-interface/v1/heartbeat/webHeartBeat"
            | "/xlive/app-ucenter/v1/fansMedal/GetActivatedMedalInfo" | "/xlive/web-ucenter/user/MedalWall") {
            "https://t.bilibili.com/"
        } else {
            "https://live.bilibili.com/"
        };
        let redact_request = self.logs.as_ref().is_none_or(|view| {
            view.lock().unwrap().request_template_redaction()
        });
        let template = safe_request_template_with_redaction(base, path, encoding, &p, referer, &self.cookie, redact_request);
        let req = match encoding {
            Encoding::Query => self.client.get(&url).query(&p),
            Encoding::Form => self.client.post(&url).form(&p),
            Encoding::SignedForm(query) => self.client.post(format!("{url}?{query}")).form(&p),
            Encoding::Multipart => {
                let form = p.into_iter().fold(reqwest::multipart::Form::new(), |form, (key, value)| form.text(key, value));
                let req = self.client.post(&url).multipart(form);
                if path == "/msg/send" { req.query(&[("web_location", "0.0")]) } else { req }
            }
        };
        let req = api_headers(base, post, referer).into_iter()
            .fold(req.header("Cookie", self.cookie_header(base)), |req, (name, value)| req.header(name, value));
        self.diagnostic(request, LogEvent::Start(kind), Some(&template), |_| format!("{} {action} · 准备请求", if post { "POST" } else { "GET" }));
        // 准备日志也可能等锁。写完再读一遍实时开关和截止时间，避免用排队前的判断放行。
        if post { self.check_write()?; } else { self.guard()?; }
        let started_at = std::time::Instant::now();
        let future = async {
            // 进入发送阶段就置位。即使随后发生本地错误，调用方也不能据此断定服务端没有收到请求。
            // 补查在这里记时，排队或最终检查时被取消的请求不会消耗一次退避机会。
            if post { if let Some(started) = &self.write_started { started.store(true, Ordering::Relaxed); } }
            else if let Some(check) = &self.result_check { check.sent_at.store(now(), Ordering::Relaxed); }
            req.send().await
        };
        // 已进入发送阶段的写请求不因停止信号被丢弃，仍等待响应或请求自身报错。
        let response = if post { future.await } else {
            tokio::select! { response = future => response, _ = self.cancelled() => bail!(LocalCancellation("监控已暂停")) }
        };
        if response.as_ref().is_ok_and(|res| matches!(res.status().as_u16(), 429 | 412)) {
            self.start_shared_cooldown();
        }
        let response_failure = response.as_ref().err().map(TransportClass::classify);
        // 此处只知道传输错误或 HTTP 状态。正文可能仍在传输，业务码和正文摘要稍后才记录。
        self.diagnostic(request, LogEvent::End(kind), Some(&template), |_| {
            let status = match (&response, response_failure) {
                (Ok(res), _) => format!("HTTP {}", res.status().as_u16()),
                (Err(_), Some(class)) => format!("未收到响应 · {}", class.label()),
                (Err(_), None) => "未收到响应".to_owned(),
            };
            format!("{action} · {status} · {} 毫秒", started_at.elapsed().as_millis())
        });
        let mut res = response.map_err(|_| {
            let class = response_failure.unwrap_or(TransportClass::Other);
            transport_error(class, if post { "提交网络异常，结果未知；不自动重提" } else { "网络连接失败或超时" })
        })?;
        if path != NAV && res.status().as_u16() == 401 { self.request_login_check(); }
        ensure!(res.status().is_success(), "HTTP {}", res.status().as_u16());
        // 按实际收到的分块累计限制为 2 MiB。中断、超限和无效 JSON 都没有可靠的业务结果。
        let body_failure = |received: usize, reason: &str, class: Option<TransportClass>| {
                self.diagnostic(request, LogEvent::Response(kind), Some(&template), |_| {
                let class = class.map_or_else(String::new, |class| format!(" · {}", class.label()));
                format!("{action} · {received} 字节 · {reason}{class}，未保留正文")
            });
        };
        let mut bytes = Vec::new();
        loop {
            // 停止需同时取消 GET 的正文读取；POST 继续读取，直到完成、超时或其他错误。
            let chunk = if post { res.chunk().await } else {
                tokio::select! { chunk = res.chunk() => chunk, _ = self.cancelled() => bail!(LocalCancellation("监控已暂停")) }
            };
            let Some(chunk) = chunk.map_err(|error| {
                let class = TransportClass::classify_chunk(&error);
                let reason = "读取响应中断，结果可能未知";
                body_failure(bytes.len(), reason, Some(class));
                transport_error(class, reason)
            })? else { break; };
            let received = bytes.len() + chunk.len();
            if received > 2 * 1024 * 1024 {
                let reason = "接口响应超过2MiB限制";
                body_failure(received, reason, None);
                bail!(reason);
            }
            bytes.extend_from_slice(&chunk);
        }
        let mut body: Value = serde_json::from_slice(&bytes).inspect_err(|_| {
            body_failure(bytes.len(), "非有效 JSON", None);
        }).context("接口响应不是有效JSON")?;
        let code = business_code(&body["code"]);
        // 只有登录接口能确认过期。业务接口报未登录时先阻止写入，合并同一账号的核验请求。
        if path == NAV && (code == Some(-101) || (code == Some(0) && body["data"]["isLogin"] == false)) {
            let mut reads = self.recent.lock().unwrap();
            self.expired.store(true, Ordering::Release);
            self.login_check_requested.store(false, Ordering::Release);
            *reads = RecentReads::default();
        } else if path != NAV && code == Some(-101) {
            let mut reads = self.recent.lock().unwrap();
            self.login_unverified.store(true, Ordering::Release);
            *reads = RecentReads::default();
            self.request_login_check();
        } else if path != NAV && code == Some(-111) {
            self.request_login_check();
        }
        // -352 仅拒绝当前请求并保留人工验证提示，不启动或清除共享冷却。
        if matches!(code, Some(-412 | -509 | -799 | 429)) { self.start_shared_cooldown(); }
        let anchor_result = kind == RequestKind::Result && path == "/xlive/lottery-interface/v1/Anchor/Check";
        if let Some(view) = &self.logs {
            // 脱敏和序列化在共享锁外完成，保留整个响应信封，不改变业务代码读取的 data。
            let redaction = view.lock().unwrap().response_redaction(kind);
            // SPI 原始正文包含设备标识，即使用户关闭一般响应脱敏也不能把其写入日志。
            let response = redaction.map(|redact| crate::logging::ResponseBody::with_redaction(&body, redact || path == BUVID3));
            view.lock().unwrap().log_response_with_template(request, response, Some(template.clone().into()), |brief| {
                let shape = if anchor_result && code == Some(0) && body.get("data") == Some(&Value::Null) {
                    "暂未获取到开奖名单，等待核对".to_owned()
                } else { response_shape(&body["data"], brief) };
                let status = code.map_or_else(|| "业务码缺失或无效".into(), |c| format!("业务码 {c}"));
                format!("{action} · {status} · {} 字节 · {shape}", bytes.len())
            });
        }
        let code = code.context("响应缺少code或格式无效")?;
        // 仅两个抽奖参与接口接受特殊业务码 9100001，查询、关注和勋章请求仍按错误处理。
        // 业务拒绝按操作分类，错误说明只取服务端简短提示，不拼入整份响应。
        if code != 0 && !(joining && code == 9100001) {
            let message = [body["message"].as_str(), body["msg"].as_str()]
                .into_iter()
                .flatten()
                .map(str::trim)
                .find(|message| !message.is_empty() && *message != "0")
                .map(|message| crate::lottery_info::bounded(message, 160));
            let detail = match message {
                Some(message) => format!("接口返回错误码 {code}：{message}"),
                None => format!("接口返回错误码 {code}"),
            };
            if joining { return Err(JoinRejected(detail).into()); }
            if lottery_write { return Err(FollowRejected(detail).into()); }
            if post && matches!(path, MEDAL_LIKE | "/msg/send") { return Err(MedalRejected(detail).into()); }
            anyhow::bail!(detail);
        }
        ensure!(!anchor_result || body.get("data").is_some(), "天选开奖响应缺少 data 字段");
        Ok(body["data"].take())
    }
    pub(crate) fn expired(&self) -> bool { self.expired.load(Ordering::Acquire) }
    pub(crate) fn login_unverified(&self) -> bool { self.login_unverified.load(Ordering::Acquire) }

    // 多个接口异常合并成一个待办位，已确认过期则交给重新登录流程，不再重复安排核验。
    pub(crate) fn request_login_check(&self) {
        if !self.expired() { self.login_check_requested.store(true, Ordering::Release); }
    }

    // 取走待办不代表核验成功，也不解除 login_unverified。只有 fetch_nav 确认账号后才允许写入。
    pub(crate) fn take_login_check(&self) -> bool {
        self.login_check_requested.swap(false, Ordering::AcqRel) && !self.expired()
    }

    // 只发布工作台已核对过的规范房间号。换房、换主播时同时撤销另一方向的旧映射。
    pub(crate) fn record_room(&self, room: u64, anchor: u64, live: u64, at: Instant) {
        if room == 0 || anchor == 0 || live > 2 { return; }
        let mut reads = self.recent.lock().unwrap();
        if self.expired() || reads.rooms.get(&room).is_some_and(|old| old.at > at)
            || reads.anchors.get(&anchor).and_then(|id| reads.rooms.get(id)).is_some_and(|old| old.at > at) { return; }
        if reads.rooms.len() >= 10000 && !reads.rooms.contains_key(&room) {
            reads.rooms.clear();
            reads.anchors.clear();
        }
        if let Some(old) = reads.rooms.remove(&room) { reads.anchors.remove(&old.anchor); }
        if let Some(old) = reads.anchors.insert(anchor, room) { reads.rooms.remove(&old); }
        reads.rooms.insert(room, RoomRead { room, anchor, live, at });
        reads.room_revision = reads.room_revision.wrapping_add(1);
        self.observe_stream(room, anchor, Some(live), at, now().saturating_sub(at.elapsed().as_secs()));
    }

    pub(crate) fn observe_stream(&self, room: u64, anchor: u64, live: Option<u64>, at: Instant, observed_at: u64) {
        if !self.expired() {
            self.streams.state.lock().unwrap().observe(room, anchor, live, at, observed_at);
        }
    }

    /// 两个工作线程串行提交。写库期间仍可接收新观测；仅成功后移除对应前缀，失败保留重试。
    pub(crate) fn flush_stream_events(&self, save: impl FnOnce(&[StreamEvent]) -> Result<()>) -> Result<()> {
        let _writer = self.streams.writer.lock().unwrap();
        let events = self.streams.state.lock().unwrap().pending.clone();
        if !events.is_empty() {
            save(&events)?;
            self.streams.state.lock().unwrap().pending.drain(..events.len());
        }
        Ok(())
    }

    pub(crate) fn room_revision(&self) -> u64 {
        self.recent.lock().unwrap().room_revision
    }

    // 返回同主播或同房间的最新观测，调用方必须区分身份变化和完全未监控。
    pub(crate) fn recent_room(&self, anchor: u64, room: u64) -> Option<RoomRead> {
        let reads = self.recent.lock().unwrap();
        let by_anchor = reads.anchors.get(&anchor).and_then(|id| reads.rooms.get(id));
        by_anchor.into_iter().chain(reads.rooms.get(&room)).max_by_key(|r| r.at)
            .filter(|r| r.at.elapsed() < READ_TTL).copied()
    }

    fn recent_identity(&self) -> Option<(u64, String)> {
        let reads = self.recent.lock().unwrap();
        let (at, uid, name) = reads.login.as_ref()?;
        (!self.expired() && at.elapsed() < READ_TTL).then(|| (*uid, name.clone()))
    }

    // 优先复用一分钟内的已核验身份。只等待已有工作台核验释放锁，再检查一次缓存，避免平白重复查询。
    pub(crate) async fn medal_identity(&self) -> Result<(u64, String)> {
        self.guard()?;
        if let Some(login) = self.recent_identity() { return Ok(login); }
        // 工作台已在核验时等它返回。勋章批次自身串行，暂停或等发送间隔时不占工作台的锁。
        drop(self.guarded_lock(&self.nav_turn).await?);
        if let Some(login) = self.recent_identity() { return Ok(login); }
        let nav = self.fetch_nav(false).await?;
        let uid = if nav["isLogin"] == true { num(&nav["mid"]) } else { 0 };
        Ok((uid, text(&nav["uname"]).to_owned()))
    }

    // signing 区分刷新签名材料和主动验登录。图片字段能生成口令，但不足以恢复一个待核实的账号。
    async fn fetch_nav(&self, signing: bool) -> Result<Value> {
        let nav = self.get(MAIN, NAV, &[]).await?;
        let uid = num(&nav["mid"]);
        let mut reads = self.recent.lock().unwrap();
        // 签名刷新可能只有图片字段，不能据此清空房间或解除账号失效标记。
        if signing && (self.expired() || self.login_unverified.load(Ordering::Acquire) || nav["isLogin"].is_null()) { return Ok(nav); }
        if nav["isLogin"] == true && uid > 0 && self.check_uid(uid).is_ok() {
            if reads.login.as_ref().is_some_and(|(_, old, _)| *old != uid) { *reads = RecentReads::default(); }
            reads.login = Some((Instant::now(), uid, text(&nav["uname"]).to_owned()));
            self.login_unverified.store(false, Ordering::Release);
            self.login_check_requested.store(false, Ordering::Release);
            self.expired.store(false, Ordering::Release);
        } else {
            *reads = RecentReads::default();
        }
        Ok(nav)
    }

    pub async fn nav(&self) -> Result<Value> {
        let nav = {
            let _turn = self.guarded_lock(&self.nav_turn).await?;
            self.fetch_nav(false).await?
        };
        // 等签名锁前已发布登录结果，勋章墙不需要签名口令。
        if let Ok(key) = wbi_key(&nav) { *self.guarded_lock(&self.key).await? = Some((now(), key)); }
        Ok(nav)
    }
    /// 只限制单次请求的房间数。分批、短号匹配和缺失条目的单房间回退由调度器处理。
    pub async fn room_base_info(&self, rooms: &[u64]) -> Result<Value> {
        ensure!(!rooms.is_empty() && rooms.len() <= 50, "房间批量查询范围1–50");
        let mut params: Vec<_> = rooms.iter().map(|id| ("room_ids", id.to_string())).collect();
        params.push(("req_biz", "web_room_componet".into()));
        self.get(LIVE, "/xlive/web-room/v1/index/getRoomBaseInfo", &params).await
    }
    /// 详情单次匿名读取。沿用已有请求队列和冷却，不带账号凭据，也不采集榜单用户的响应正文。
    pub(crate) async fn room_online_count(
        account: Option<Self>, stop: Arc<AtomicBool>, room: u64, anchor: u64,
    ) -> Result<u64> {
        ensure!(room > 0 && anchor > 0, "房间号或主播 UID 无效");
        let mut guest = Self::new(String::new(), stop)?;
        if let Some(api) = account {
            #[cfg(test)]
            if let Some(endpoint) = api.test_endpoint { guest = guest.with_test_endpoint(endpoint); }
            guest.gate = api.gate;
            guest.request_gap_ms = api.request_gap_ms;
            guest.cooldown = api.cooldown;
        }
        let data = guest.get(LIVE, ONLINE_GOLD_RANK, &[
            ("ruid", anchor.to_string()), ("roomId", room.to_string()),
            ("page", "1".into()), ("pageSize", "1".into()), ("platform", "web".into()),
        ]).await?;
        // 不能用 num：字段缺失、缩略文案和合法的 0 人必须区分。
        let count = &data["onlineNum"];
        count.as_u64().or_else(|| count.as_str()?.parse().ok()).context("在线人数缺失或无效")
    }
    pub async fn medal_wall(&self, uid: u64) -> Result<Value> {
        ensure!(uid > 0, "勋章墙账号无效"); self.check_uid(uid)?;
        self.get(LIVE, "/xlive/web-ucenter/user/MedalWall", &[("target_id", uid.to_string())]).await
    }
    pub async fn medal_detail(&self, anchor: u64) -> Result<Value> {
        ensure!(anchor > 0, "主播UID无效");
        self.get(LIVE, "/xlive/app-ucenter/v1/fansMedal/GetActivatedMedalInfo", &[
            ("csrf", cookie_value(&self.cookie, "bili_jct").unwrap_or("").into()),
            ("platform", "pc".into()), ("target_id", anchor.to_string()),
            ("scene", "club".into()), ("web_location", "0.0".into())]).await
    }
    /// 提交单次观看心跳，不在本地推断观看任务已经完成。
    pub async fn medal_heartbeat(&self, room: u64) -> Result<()> {
        ensure!(room > 0, "房间号无效");
        let hb = base64::engine::general_purpose::STANDARD.encode(format!("60|{room}|1|0"));
        self.get(TRACE, "/xlive/rdata-interface/v1/heartbeat/webHeartBeat", &[("hb", hb), ("pf", "web".into())]).await?;
        Ok(())
    }
    pub async fn like_medal(&self, uid: u64, room: u64, anchor: u64, clicks: u64) -> Result<()> {
        ensure!(uid > 0 && room > 0 && anchor > 0 && (1..=MAX_MEDAL_CLICKS).contains(&clicks), "点赞参数无效");
        self.check_uid(uid)?;
        self.check_write()?;
        ensure!(cookie_value(&self.cookie, "bili_jct").is_some_and(|value| !value.is_empty()), "缺少CSRF凭据，请重新登录");
        self.ensure_buvid3().await?;
        self.post(LIVE, MEDAL_LIKE, &[("click_time", clicks.to_string()), ("room_id", room.to_string()),
            ("anchor_id", anchor.to_string()), ("uid", uid.to_string())]).await?;
        Ok(())
    }
    /// 等到距上一次弹幕请求返回满 5 秒。这里读取快照后释放锁，不预占下一次发送权。
    pub(crate) async fn wait_danmaku_gap(&self) -> Result<()> {
        let last = *self.guarded_lock(&self.danmaku_return).await?;
        self.wait_after_danmaku(last).await
    }
    async fn wait_after_danmaku(&self, last: Option<tokio::time::Instant>) -> Result<()> {
        if let Some(last) = last {
            let due = last + Duration::from_secs(5);
            while tokio::time::Instant::now() < due {
                self.guard()?;
                tokio::time::sleep_until(due.min(tokio::time::Instant::now() + Duration::from_millis(100))).await;
            }
        }
        self.guard()
    }
    /// 持有弹幕锁复查间隔，直到请求返回。已尝试发送就从返回时刻重算 5 秒间隔，
    /// 即使提交失败、切换房间或开始同源新批次也要等待。发送前取消不重置间隔。
    pub async fn medal_danmaku(&self, room: u64, message: &str) -> Result<()> {
        ensure!(room > 0, "房间号无效"); crate::medal::validate_message(message)?;
        let mut last = self.guarded_lock(&self.danmaku_return).await?;
        self.wait_after_danmaku(*last).await?;
        let started = self.write_started.clone().unwrap_or_default();
        let result = self.with_write_started(started.clone()).request(Encoding::Multipart, LIVE, "/msg/send", &[
            ("bubble", "0".into()), ("msg", message.into()), ("color", "16777215".into()),
            ("mode", "1".into()), ("room_type", "0".into()), ("jumpfrom", "0".into()),
            ("reply_mid", "0".into()), ("reply_attr", "0".into()), ("replay_dmid", "".into()),
            ("statistics", r#"{"appId":100,"platform":5}"#.into()), ("reply_type", "0".into()),
            ("reply_uname", "".into()), ("data_extend", r#"{"trackid":"-99998"}"#.into()),
            ("fontsize", "25".into()), ("rnd", now().to_string()), ("roomid", room.to_string())]).await;
        if started.load(Ordering::Relaxed) { *last = Some(tokio::time::Instant::now()); }
        let data = result?;
        // 顶层业务码成功时，内容层仍可能报告拒绝，不能提前计入成功次数。
        if data["message"].as_str().is_some_and(|message| !message.is_empty()) {
            return Err(MedalRejected("弹幕未确认被接受，请检查内容或直播间限制".into()).into());
        }
        Ok(())
    }
    async fn signed(&self, params: &[(&str, String)]) -> Result<String> {
        // 持有口令锁完成失效刷新，避免并发任务重复获取；锁等待本身可被停止打断。
        self.guard()?;
        let mut cache = self.guarded_lock(&self.key).await?;
        if cache.as_ref().is_none_or(|(ts, _)| now().saturating_sub(*ts) > 6 * 3600) {
            let _turn = self.guarded_lock(&self.nav_turn).await?;
            let nav = self.fetch_nav(true).await?;
            *cache = Some((now(), wbi_key(&nav)?));
        }
        Ok(sign_query(params, &cache.as_ref().unwrap().1, now()))
    }
    pub async fn danmu_info(&self, room: u64) -> Result<Value> {
        ensure!(room > 0, "房间号无效");
        let query = self.signed(&[("id", room.to_string()), ("type", "0".into()), ("web_location", "444.8".into())]).await?;
        let decoded: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
        let refs: Vec<(&str, String)> = decoded.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        self.get(LIVE, "/xlive/web-room/v1/index/getDanmuInfo", &refs).await
    }
    // 只构造一次参与请求，不负责防重落盘或自动重提。调用方须先登记待确认记录，再按回执更新状态。
    pub async fn join_red(&self, uid: u64, anchor: u64, room: u64, id: u64) -> Result<Value> {
        ensure!([uid,anchor,room,id].iter().all(|n|*n>0), "红包参与参数缺失");
        self.check_uid(uid)?;
        self.post(LIVE, RED_DRAW, &[
            ("uid",uid.to_string()),("ruid",anchor.to_string()),("room_id",room.to_string()),("lot_id",id.to_string()),
            ("spm_id","live.live-room-detail.red-envelope.extract".into()),("jump_from","".into()),("session_id","".into()),
            ("statistics",json!({"appId":0,"platform":3,"version":"","abtest":""}).to_string())]).await
    }
    /// 按房间查询当前天选，接口并未绑定旧场次。用于补查时由引擎核对返回的活动编号。
    pub async fn anchor_check(&self, room: u64) -> Result<Value> {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
        self.get(LIVE, "/xlive/lottery-interface/v1/Anchor/Check", &[("roomid", room.to_string()), ("_", stamp.to_string())]).await
    }
    /// 只读前三页中奖历史。未在这些页找到记录并不能证明未中奖。
    pub async fn award_history(&self, page: u64) -> Result<Value> {
        ensure!((1..=3).contains(&page), "天选记录页码无效");
        self.get(LIVE, AWARD_RECORD, &[("page", page.to_string())]).await
    }
    // 签名刷新是独立 GET，可在 POST 前被取消。follow 表示本轮刚完成新增关注，不能替代关注关系查询。
    pub async fn join_anchor(&self, room: u64, id: u64, follow: bool) -> Result<Value> {
        ensure!(room>0&&id>0,"天选参与参数缺失");
        let mut params = vec![("id", id.to_string()), ("room_id", room.to_string()), ("platform", "pc".into()),
            ("spm_id", "444.8.interaction.anchor_draw_auto".into()), ("jump_from_str", "".into()), ("session_id", "".into()),
            ("live_statistics", json!({"pc_client":"pink","jumpfrom":"-99998","room_category":"0","lottery_id":id,"lottery_type":1,"trackid":"-99998"}).to_string())];
        if follow { params.push(("follow", "true".into())); }
        // 参与参数随表单提交，查询部分单独构造。
        let query = self.signed(&[]).await?;
        self.request(Encoding::SignedForm(&query), LIVE, ANCHOR_JOIN, &params).await
    }
}

/// Request templates are independent of summaries and capped independently of the log buffer.
const REQUEST_TEMPLATE_MAX_BYTES: usize = 8 * 1024;
const REQUEST_TEMPLATE_OMITTED: &str = "请求模板已省略（超过安全大小上限）";
const REDACTED_VALUE: &str = "[已隐藏]";
const REDACTED_FIELD: &str = "[字段名已隐藏]";

fn diagnostic_base(base: &str) -> Option<&'static str> {
    match base { LIVE => Some(LIVE), MAIN => Some(MAIN), TRACE => Some(TRACE), _ => None }
}

/// A parameter name is public only when both its endpoint and name are known locally.
/// The value is intentionally never inspected by this function.
fn diagnostic_parameter(path: &str, name: &str) -> bool {
    let fields: &[&str] = match path {
        NAV | BUVID3 => &[],
        "/x/relation" => &["fid"],
        "/x/relation/modify" => &["fid", "act", "re_src", "csrf", "csrf_token", "visit_id"],
        "/room/v1/Room/room_init" => &["id"],
        "/room/v1/Room/getRoomInfoOld" => &["mid", "id"],
        "/xlive/web-room/v1/index/getRoomBaseInfo" => &["room_ids", "req_biz"],
        "/xlive/web-room/v1/index/getDanmuInfo" => &["id", "type", "web_location"],
        "/xlive/web-ucenter/user/MedalWall" => &["target_id"],
        "/xlive/app-ucenter/v1/fansMedal/GetActivatedMedalInfo" => &["csrf", "platform", "target_id", "scene", "web_location"],
        MEDAL_LIKE => &["csrf", "click_time", "room_id", "anchor_id", "uid"],
        "/xlive/rdata-interface/v1/heartbeat/webHeartBeat" => &["hb", "pf"],
        "/xlive/lottery-interface/v1/Anchor/Check" => &["roomid", "_"],
        ANCHOR_JOIN => &["id", "room_id", "platform", "spm_id", "jump_from_str", "session_id", "live_statistics", "follow", "csrf", "csrf_token", "visit_id"],
        AWARD_RECORD => &["page"],
        "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners" => &["lot_id", "write_off_only"],
        "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList" => &["room_id"],
        "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo" => &["room_id", "lot_id"],
        RED_DRAW => &["uid", "ruid", "room_id", "lot_id", "spm_id", "jump_from", "session_id", "statistics", "csrf", "csrf_token", "visit_id"],
        FOLLOW_SENDER => &["uid", "target_uid", "room_id", "spm_id", "jump_from", "session_id", "csrf", "csrf_token", "visit_id"],
        "/msg/send" => &["bubble", "msg", "color", "mode", "room_type", "jumpfrom", "reply_mid", "reply_attr", "replay_dmid", "statistics", "reply_type", "reply_uname", "data_extend", "fontsize", "rnd", "roomid", "csrf", "csrf_token"],
        _ => &[],
    };
    fields.contains(&name)
}

fn diagnostic_signed_query_name(path: &str, name: &str) -> bool {
    path == ANCHOR_JOIN && matches!(name, "wts" | "w_rid")
}

fn template_query(query: &str, path: &str) -> String {
    if query.is_empty() { return String::new(); }
    if query.len() > REQUEST_TEMPLATE_MAX_BYTES { return String::new(); }
    let mut out = String::new();
    for (index, (name, _)) in url::form_urlencoded::parse(query.as_bytes()).enumerate() {
        if index == 0 { out.push('?'); } else { out.push('&'); }
        if diagnostic_signed_query_name(path, &name) { out.push_str(&name); }
        else { out.push_str(REDACTED_FIELD); }
        out.push('=');
        out.push_str(REDACTED_VALUE);
        if out.len() > REQUEST_TEMPLATE_MAX_BYTES { return String::new(); }
    }
    out
}

// Windows command lines use double quotes; escape embedded quotes for curl.exe's argv parser.
fn push_curl_arg(out: &mut String, value: &str) {
    out.push_str(" \"");
    out.push_str(&value.replace('"', "\\\""));
    out.push('"');
}

/// Build a request template using a static endpoint allowlist. The default wrapper
/// always redacts request fields; the explicit opt-out preserves captured values.
fn safe_request_template(base: &str, path: &str, encoding: Encoding<'_>, params: &[(String, String)], referer: &str) -> String {
    safe_request_template_with_redaction(base, path, encoding, params, referer, REDACTED_VALUE, true)
}

fn safe_request_template_with_redaction(base: &str, path: &str, encoding: Encoding<'_>, params: &[(String, String)], referer: &str, cookie: &str, redact_values: bool) -> String {
    let Some(base) = diagnostic_base(base) else { return REQUEST_TEMPLATE_OMITTED.into() };
    let method = if encoding == Encoding::Query { "GET" } else { "POST" };
    let Some(endpoint) = diagnostic_endpoint(path) else { return REQUEST_TEMPLATE_OMITTED.into() };
    let query = match encoding {
        Encoding::SignedForm(query) => if redact_values { template_query(query, path) } else { format!("?{query}") },
        Encoding::Multipart if path == "/msg/send" => if redact_values { "?web_location=[已隐藏]".into() } else { "?web_location=0.0".into() },
        _ => String::new(),
    };
    if matches!(encoding, Encoding::SignedForm(_)) && query.is_empty() { return REQUEST_TEMPLATE_OMITTED.into(); }
    let referer = if referer == "https://t.bilibili.com/" { "https://t.bilibili.com/" } else { "https://live.bilibili.com/" };
    let mut headers = api_headers(base, method == "POST", referer);
    headers.push(("User-Agent", USER_AGENT));
    let mut out = format!("{method} {base}{endpoint}{query}\n请求头（应用设置/客户端默认）:");
    for (name, value) in &mut headers {
        if redact_values && *name == "Accept-Language" { *value = REDACTED_VALUE; }
        out.push_str(&format!("\n{name}: {value}"));
    }
    out.push_str("\nCookie: ");
    out.push_str(if redact_values { REDACTED_VALUE } else { cookie });
    if base == TRACE { out.push_str("\nAccept: */*（客户端默认）"); }
    match encoding {
        Encoding::Form | Encoding::SignedForm(_) => out.push_str("\nContent-Type: application/x-www-form-urlencoded"),
        Encoding::Multipart => out.push_str("\nContent-Type: multipart/form-data; boundary=[自动生成，已隐藏]"),
        Encoding::Query => {}
    }
    let curl_title = if redact_values {
        "\n\ncURL（字段值与凭据已隐藏，不能直接重放）:\ncurl.exe --request "
    } else {
        "\n\ncURL（完整字段和值已显示，可能包含凭据）:\ncurl.exe --request "
    };
    out.push_str(curl_title);
    out.push_str(method);
    push_curl_arg(&mut out, &format!("{base}{endpoint}{query}"));
    if method == "GET" { out.push_str(" --get"); }
    for (name, value) in headers {
        out.push_str(" --header");
        push_curl_arg(&mut out, &format!("{name}: {value}"));
    }
    out.push_str(" --header");
    push_curl_arg(&mut out, &format!("Cookie: {}", if redact_values { REDACTED_VALUE } else { cookie }));
    for (key, value) in params {
        let safe_key = if !redact_values || diagnostic_parameter(path, key) { key.as_str() } else { REDACTED_FIELD };
        let rendered = if redact_values { REDACTED_VALUE } else { value.as_str() };
        match encoding {
            Encoding::Multipart => { out.push_str(" --form"); push_curl_arg(&mut out, &format!("{safe_key}={rendered}")); }
            _ => { out.push_str(" --data-urlencode"); push_curl_arg(&mut out, &format!("{safe_key}={rendered}")); }
        }
        if out.len() > REQUEST_TEMPLATE_MAX_BYTES { return REQUEST_TEMPLATE_OMITTED.into(); }
    }
    if redact_values {
        out.push_str("\n参数值、Cookie、CSRF 与签名均未采集；复制内容适合排查/分享，不包含可重放凭据。传输层自动生成的头（如 Host、Content-Length、multipart boundary）未保存。\n");
    } else {
        out.push_str("\n已显示完整请求字段和值，包含 Cookie、CSRF、签名及敏感参数；复制内容可能包含可重放凭据，请勿分享。传输层自动生成的头（如 Host、Content-Length、multipart boundary）未保存。\n");
    }
    if out.len() > REQUEST_TEMPLATE_MAX_BYTES { REQUEST_TEMPLATE_OMITTED.into() } else { out }
}

// 只返回已知的静态路径。动态路径、参数和签名不能进入请求摘要。
pub(crate) fn diagnostic_endpoint(path: &str) -> Option<&'static str> {
    const PATHS: &[&str] = &[
        "/x/web-interface/nav", "/x/relation", "/x/relation/modify", "/msg/send",
        "/room/v1/Room/room_init", "/room/v1/Room/getRoomInfoOld",
        "/xlive/web-room/v1/index/getRoomBaseInfo", "/xlive/web-room/v1/index/getDanmuInfo",
        "/xlive/web-ucenter/user/MedalWall", "/xlive/app-ucenter/v1/fansMedal/GetActivatedMedalInfo",
        MEDAL_LIKE, "/xlive/rdata-interface/v1/heartbeat/webHeartBeat",
        "/xlive/lottery-interface/v1/Anchor/Check", ANCHOR_JOIN, AWARD_RECORD,
        "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners",
        "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList",
        "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo",
        "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketDraw",
        "/xlive/lottery-interface/v1/popularityRedPocket/FollowSender",
    ];
    PATHS.iter().copied().find(|&known| known == path)
}

/// Preserve only a small, explicit set of identifiers from endpoints whose parameter semantics are known.
/// This is a local search key, not a general request-parameter logger. Duplicate or malformed values are ignored.
fn diagnostic_lookup(path: &str, params: &[(&str, String)]) -> RequestLookup {
    let number = |name: &str| {
        let mut values = params.iter().filter(|(key, _)| *key == name);
        let first = values.next()?.1.as_str();
        if values.next().is_some() || first.is_empty() || !first.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        first.parse::<u64>().ok().filter(|value| *value > 0)
    };
    let room_id = match path {
        "/xlive/lottery-interface/v1/Anchor/Check" => number("roomid"),
        ANCHOR_JOIN | RED_DRAW
        | "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo"
        | "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList"
        | FOLLOW_SENDER => number("room_id"),
        "/room/v1/Room/room_init" | "/room/v1/Room/getRoomInfoOld" => number("id"),
        _ => None,
    };
    let lottery_id = match path {
        ANCHOR_JOIN => number("id"),
        RED_DRAW | "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo"
            | "/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners" => number("lot_id"),
        _ => None,
    };
    RequestLookup { room_id, lottery_id }
}

fn request_label(path: &str, kind: RequestKind, params: &[(&str, String)]) -> &'static str {
    if kind == RequestKind::Write && path == "/x/relation/modify"
        && params.iter().any(|(key, value)| *key == "act" && value == "2") {
        return "取关";
    }
    match path.rsplit('/').next().unwrap_or_default() {
        "nav" => "账号验证",
        "getRoomBaseInfo" => "批量房间状态",
        "room_init" | "getRoomInfoOld" => "房间状态",
        "getDanmuInfo" => "弹幕连接准备",
        "Check" if kind == RequestKind::Result => "天选开奖核对",
        "Check" => "天选轮询",
        "AwardRecord" => "天选中奖历史核对",
        "RedPocketGetWinners" => "红包开奖核对",
        "RedPocketActiveList" => "红包轮询",
        "RedPocketGetInfo" => "红包详情",
        "relation" => "关注状态",
        "modify" | "FollowSender" => "关注",
        "Join" => "天选参与",
        "RedPocketDraw" => "红包参与",
        "MedalWall" => "勋章墙",
        "GetActivatedMedalInfo" => "勋章进度",
        "likeReportV3" => "勋章点赞",
        "send" => "任务弹幕",
        "webHeartBeat" => "观看心跳",
        _ => "其他接口",
    }
}

#[cfg(test)]
mod diagnostic_lookup_tests {
    use super::*;

    #[test]
    fn relation_write_labels_distinguish_unfollow_from_follow() {
        let label = |path: &str, act: &str| request_label(path, RequestKind::Write, &[("act", act.into())]);
        assert_eq!(label("/x/relation/modify", "2"), "取关");
        assert_eq!(label("/x/relation/modify", "1"), "关注");
        assert_eq!(label(FOLLOW_SENDER, "2"), "关注");
    }

    #[test]
    fn only_whitelisted_lottery_identifiers_are_retained_for_search() {
        let red = diagnostic_lookup(RED_DRAW, &[
            ("uid", "123456".into()), ("room_id", "42".into()), ("lot_id", "29212676".into()),
            ("session_id", "private-session".into()),
        ]);
        assert_eq!(red, RequestLookup { room_id: Some(42), lottery_id: Some(29212676) });

        let anchor = diagnostic_lookup(ANCHOR_JOIN, &[("id", "77".into()), ("room_id", "9".into())]);
        assert_eq!(anchor, RequestLookup { room_id: Some(9), lottery_id: Some(77) });
        let result = diagnostic_lookup("/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners", &[("lot_id", "29212676".into())]);
        assert_eq!(result, RequestLookup { room_id: None, lottery_id: Some(29212676) });

        // Arbitrary endpoints, similarly named fields, and non-numeric inputs are never indexed.
        assert_eq!(diagnostic_lookup("/untrusted", &[("room_id", "42".into()), ("id", "77".into())]), RequestLookup::default());
        assert_eq!(diagnostic_lookup(RED_DRAW, &[("room_id", "42".into()), ("lot_id", "private".into())]),
            RequestLookup { room_id: Some(42), lottery_id: None });
        assert_eq!(diagnostic_lookup("/xlive/lottery-interface/v1/Anchor/Check", &[("roomid", "42".into()), ("id", "77".into())]),
            RequestLookup { room_id: Some(42), lottery_id: None });
        assert_eq!(diagnostic_lookup("/xlive/lottery-interface/v1/Anchor/Check/extra", &[("roomid", "42".into())]), RequestLookup::default());
        assert_eq!(diagnostic_lookup(RED_DRAW, &[("room_id", "42".into()), ("lot_id", "29212676".into()), ("lot_id", "29212677".into())]),
            RequestLookup { room_id: Some(42), lottery_id: None });
        assert_eq!(diagnostic_lookup(RED_DRAW, &[("room_id", "+42".into()), ("lot_id", "29212676".into())]),
            RequestLookup { room_id: None, lottery_id: Some(29212676) });
        for invalid in ["", "0", "-1", " 42", "42 ", "4.2", "４２", "18446744073709551616", "42?token=private"] {
            assert_eq!(diagnostic_lookup(RED_DRAW, &[("room_id", invalid.into()), ("lot_id", invalid.into())]), RequestLookup::default(), "{invalid:?}");
        }
        assert_eq!(diagnostic_lookup(RED_DRAW, &[("lot_id", "42".into()), ("lot_id", "42".into())]), RequestLookup::default());
        assert_eq!(diagnostic_lookup("/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo",
            &[("room_id", "41682".into()), ("lot_id", u64::MAX.to_string())]),
            RequestLookup { room_id: Some(41682), lottery_id: Some(u64::MAX) });
    }
}

#[cfg(test)]
mod request_template_tests {
    use super::*;

    #[test]
    fn template_keeps_only_allowlisted_names_and_never_values_or_credentials() {
        let params = vec![
            ("fid".into(), "sentinel-user-value".into()),
            ("csrf".into(), "sentinel-csrf-value".into()),
            ("Cookie".into(), "sentinel-cookie-value".into()),
            ("dynamic_field_name".into(), "sentinel-dynamic-value".into()),
        ];
        let template = safe_request_template(MAIN, "/x/relation/modify", Encoding::Form, &params, "https://live.bilibili.com/");
        for sentinel in ["sentinel-user-value", "sentinel-csrf-value", "sentinel-cookie-value", "sentinel-dynamic-value"] {
            assert!(!template.contains(sentinel));
        }
        assert!(template.contains("fid=[已隐藏]"));
        assert!(template.contains("csrf=[已隐藏]"));
        assert!(template.contains("[字段名已隐藏]=[已隐藏]"));
        assert!(template.contains("Cookie: [已隐藏]"));
        assert_eq!(template.matches("Accept: application/json, text/plain, */*").count(), 2);
        assert_eq!(template.matches("Origin: https://live.bilibili.com").count(), 2);
        assert!(!template.contains("Accept: */*") && !template.contains("sec-ch-ua"));
        assert!(template.len() <= REQUEST_TEMPLATE_MAX_BYTES);
        let curl = template.lines().find(|line| line.starts_with("curl.exe ")).unwrap();
        assert!(!curl.contains('\r') && !curl.contains('\n'));
        assert!(diagnostic_parameter(RED_DRAW, "room_id"));
        assert!(!diagnostic_parameter("/x/relation", "room_id"));
        assert!(!diagnostic_parameter("/untrusted", "fid"));
        let get = safe_request_template(LIVE, "/xlive/web-ucenter/user/MedalWall", Encoding::Query,
            &[("target_id".into(), "sentinel-uid".into())], "https://live.bilibili.com/");
        assert!(get.lines().any(|line| line.starts_with("curl.exe --request GET ") && line.contains(" --get ")));
        assert!(get.contains("target_id=[已隐藏]") && !get.contains("sentinel-uid"));
        assert!(!get.contains("Origin:") && !get.contains("zh-CN"));
    }

    #[test]
    fn signed_query_names_and_send_web_location_are_visible_but_values_are_hidden() {
        let signed = safe_request_template(LIVE, ANCHOR_JOIN, Encoding::SignedForm("wts=sentinel-time&w_rid=sentinel-signature&dynamic_name=sentinel-query"), &[
            ("id".into(), "sentinel-lottery".into()), ("room_id".into(), "sentinel-room".into()),
            ("unknown_dynamic".into(), "sentinel-form".into()),
        ], "https://live.bilibili.com/");
        assert!(signed.contains("?wts=[已隐藏]&w_rid=[已隐藏]&[字段名已隐藏]=[已隐藏]"));
        assert!(signed.contains("--request POST"));
        assert!(!signed.contains("--get"));
        for sentinel in ["sentinel-time", "sentinel-signature", "sentinel-query", "sentinel-lottery", "sentinel-room", "sentinel-form"] {
            assert!(!signed.contains(sentinel));
        }

        let send = safe_request_template(LIVE, "/msg/send", Encoding::Multipart, &[("msg".into(), "sentinel-message".into())], "https://live.bilibili.com/");
        assert!(send.contains("/msg/send?web_location=[已隐藏]"));
        assert!(send.contains("--form \"msg=[已隐藏]\""));
        assert!(!send.contains("sentinel-message"));
    }

    #[test]
    fn template_allowlists_endpoints_and_enforces_a_strict_utf8_byte_limit() {
        assert_eq!(diagnostic_endpoint("/x/relation"), Some("/x/relation"));
        assert_eq!(diagnostic_endpoint("/x/relation?fid=123"), None);
        assert!(diagnostic_endpoint("/private/path").is_none());
        let huge = vec![("fid".into(), "never-read".into()); REQUEST_TEMPLATE_MAX_BYTES];
        let template = safe_request_template(MAIN, "/x/relation/modify", Encoding::Form, &huge, "https://live.bilibili.com/");
        assert_eq!(template, REQUEST_TEMPLATE_OMITTED);
        assert!(template.len() <= REQUEST_TEMPLATE_MAX_BYTES);
        assert!(!template.contains("never-read"));
        assert_eq!(safe_request_template("https://untrusted.invalid", "/x/relation", Encoding::Query, &[], "https://live.bilibili.com/"), REQUEST_TEMPLATE_OMITTED);
    }

    #[test]
    fn request_detail_can_show_all_values_when_redaction_is_disabled() {
        let template = safe_request_template_with_redaction(MAIN, "/x/relation/modify", Encoding::Form, &[
            ("fid".into(), "12345".into()),
            ("csrf".into(), "secret-csrf".into()),
            ("dynamic_field".into(), "private-value".into()),
        ], "https://live.bilibili.com/", concat!("cookie-", "sentinel"), false);
        assert!(template.contains("fid=12345"));
        assert!(template.contains("csrf=secret-csrf"));
        assert!(template.contains("dynamic_field=private-value"));
        assert!(template.contains(concat!("Cookie: cookie-", "sentinel")));
        assert!(template.contains("完整请求字段和值"));
        assert!(template.contains("cURL（完整字段和值已显示"));
        let redacted = safe_request_template_with_redaction(MAIN, "/x/relation/modify", Encoding::Form, &[
            ("fid".into(), "12345".into()),
        ], "https://live.bilibili.com/", concat!("cookie-", "sentinel"), true);
        assert!(redacted.contains("cURL（字段值与凭据已隐藏"));
        assert!(!redacted.contains("fid=12345"));

        let signed = safe_request_template_with_redaction(LIVE, ANCHOR_JOIN,
            Encoding::SignedForm("wts=clock-sentinel&w_rid=signature-sentinel"),
            &[("unknown_field".into(), "unknown-value".into())],
            "https://live.bilibili.com/", concat!("cookie-", "sentinel"), false);
        assert!(signed.contains("?wts=clock-sentinel&w_rid=signature-sentinel"));
        assert!(signed.contains("unknown_field=unknown-value"));
        assert!(signed.contains(concat!("Cookie: cookie-", "sentinel")));
    }

    #[test]
    fn medal_like_language_header_uses_a_generic_hidden_placeholder() {
        let template = safe_request_template(LIVE, MEDAL_LIKE, Encoding::Form, &[], "https://t.bilibili.com/");
        assert!(template.contains("Accept-Language: [已隐藏]"));
        assert!(!template.contains("zh-CN") && !template.contains("en-US"));
    }
}

// 简要模式只报告顶层形状。详细模式额外统计已知集合大小，避免把任意键名和值写入摘要。
fn response_shape(data: &Value, summary: bool) -> String {
    let mut shape = match data {
        Value::Object(fields) => format!("对象 {} 个字段", fields.len()),
        Value::Array(list) => format!("数组 {} 项", list.len()),
        Value::Null => "无数据".into(),
        _ => "单值".into(),
    };
    if !summary {
        for key in ["by_room_ids", "list", "lot_info", "award_users", "winner_info", "winner_list", "winners", "host_list", "medal_list"] {
            let count = match data.get(key) {
                Some(Value::Array(list)) => list.len(),
                Some(Value::Object(fields)) => fields.len(),
                _ => continue,
            };
            shape.push_str(&format!(" · {key} {count} 项"));
        }
    }
    shape
}

/// 从导航接口的两个图片文件名提取 64 字节材料，按协议置换表生成 32 字节混合口令。
fn wbi_key(nav: &Value) -> Result<String> {
    let key = |s: &str| -> Result<String> { let name = s.rsplit('/').next().context("WBI地址缺失")?; Ok(name.split('.').next().unwrap_or("").to_string()) };
    let combined = format!("{}{}", key(text(&nav["wbi_img"]["img_url"]))?, key(text(&nav["wbi_img"]["sub_url"]))?);
    ensure!(combined.len() == 64 && combined.is_ascii(), "WBI口令格式未知");
    let tab = [46,47,18,2,53,8,23,32,15,50,10,31,58,3,45,35,27,43,5,49,33,9,42,19,29,28,14,39,12,38,41,13];
    Ok(tab.iter().map(|i| combined.as_bytes()[*i] as char).collect())
}
/// 签名使用 UTF-8 字节的百分号编码，空格写成 %20，不能使用表单的加号编码。
fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() { if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { out.push(b as char); } else { out.push_str(&format!("%{b:02X}")); } }
    out
}
/// 清理协议排除字符、按键名排序并加入时间戳，然后计算 WBI 的 MD5 摘要。
// 同名参数按后项覆盖，传入的 wts 也由本次 ts 覆盖。摘要使用编码后的查询串拼接口令，不包含 w_rid 自身。
pub fn sign_query(params: &[(&str, String)], mix: &str, ts: u64) -> String {
    let mut map: BTreeMap<String, String> = params.iter().map(|(k, v)| (k.to_string(), v.chars().filter(|c| !"!'()*".contains(*c)).collect())).collect();
    map.insert("wts".into(), ts.to_string());
    let query = map.iter().map(|(k, v)| format!("{}={}", encode_component(k), encode_component(v))).collect::<Vec<_>>().join("&");
    format!("{query}&w_rid={:x}", md5::compute(format!("{query}{mix}")))
}
// 使用本地回环服务或发送前失败验证限速、取消和提交边界，不访问真实账号接口。
#[cfg(test)] pub(crate) mod tests {
    use super::*;
    // 对照天选参与、红包参与和只读查询，核对特殊成功码的适用范围及无效业务码的错误类型。
    #[test]
    fn join_codes_and_form_are_scoped_to_participation() {
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            for (body,follow) in [(r#"{"code":"0"}"#,false),(r#"{"code":9100001}"#,true),(r#"{"code":"9100001"}"#,false)] {
                let (endpoint,server)=super::medal_tests::mock(body,"");
                let api=Api::new("bili_jct=mock".into(),Arc::new(AtomicBool::new(false))).unwrap().with_test_endpoint(endpoint);
                *api.key.lock().await=Some((now(),"mock".into()));
                api.join_anchor(2,3,follow).await.unwrap();
                let request=server.join().unwrap();
                let target=request.split_whitespace().nth(1).unwrap();
                let (path,query)=target.split_once('?').unwrap();
                assert_eq!(path,ANCHOR_JOIN);
                let ts=query.split('&').next().unwrap().strip_prefix("wts=").unwrap().parse().unwrap();
                assert_eq!(query,sign_query(&[],"mock",ts));
                let form=request.split_once("\r\n\r\n").unwrap().1;
                let fields=url::form_urlencoded::parse(form.as_bytes()).into_owned().collect::<BTreeMap<_,_>>();
                assert_eq!((&*fields["id"],&*fields["room_id"],&*fields["visit_id"]),("3","2",""));
                assert_eq!(fields.get("follow").map(String::as_str),follow.then_some("true"));
                assert!(!fields.contains_key("wts")&&!fields.contains_key("w_rid"));
            }
            for (body,draw,ok,rejected) in [(r#"{"code":"9100001"}"#,true,true,false),(r#"{"code":9100001}"#,false,false,false),
                (r#"{"code":"-400"}"#,true,false,true),(r#"{"code":null}"#,true,false,false),(r#"{"code":false}"#,true,false,false)] {
                let (endpoint,server)=super::medal_tests::mock(body,"");
                let api=Api::new("bili_jct=mock".into(),Arc::new(AtomicBool::new(false))).unwrap().with_test_endpoint(endpoint);
                let result=if draw {api.join_red(1,9,2,3).await}else{api.anchor_check(2).await};
                assert_eq!(result.is_ok(),ok);
                assert_eq!(result.is_err_and(|e|e.is::<JoinRejected>()),rejected);
                let request=server.join().unwrap();
                if !draw {assert!(request.contains("Anchor/Check?roomid=2&_="));}
            }
        });
    }
    pub(crate) fn mock_sequence(bodies: &[&str]) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let bodies = bodies.iter().map(|body| (*body).to_owned()).collect::<Vec<_>>();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for body in bodies {
                let started = std::time::Instant::now();
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && started.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(5)),
                        Err(error) => panic!("mock accept failed: {error}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                requests.push(crate::test_http::request(&mut socket).unwrap());
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                socket.write_all(response.as_bytes()).unwrap();
            }
            requests
        });
        (endpoint, server)
    }
    #[test] fn cookie_parse() { assert_eq!(cookie_value("a=x; bili_jct=abc; SESSDATA=a=b", "SESSDATA"), Some("a=b")); }
    #[tokio::test]
    async fn room_online_count_respects_close_and_existing_cooldown_before_sending() {
        let api = Api::new(String::new(), Default::default()).unwrap()
            .with_test_endpoint("http://127.0.0.1:1".into());
        let stop = Arc::new(AtomicBool::new(true));
        let err = Api::room_online_count(Some(api.clone()), stop, 777, 9).await.unwrap_err();
        assert!(err.is::<LocalCancellation>());
        api.start_shared_cooldown();
        let err = Api::room_online_count(Some(api.clone()), Default::default(), 777, 9).await.unwrap_err();
        assert!(err.is::<CooldownActive>());
        assert!(api.gate.lock().await.last.is_none());
    }

    #[test]
    fn room_online_count_is_anonymous_and_only_uses_exact_rank_count() {
        let (endpoint, server) = mock_sequence(&[
            r#"{"code":0,"data":{"onlineNum":19238,"onlineNumText":"1万+","online":121711}}"#,
            r#"{"code":0,"data":{"onlineNum":0}}"#,
            r#"{"code":0,"data":{"onlineNum":"12345"}}"#,
            r#"{"code":0,"data":{"onlineNumText":"1万+","online":121711,"WatchedCount":200000}}"#,
            r#"{"code":0,"data":{"onlineNum":-1}}"#,
            r#"{"code":0,"data":{"onlineNum":"1万+"}}"#,
            r#"{"code":-101,"data":{"onlineNum":888}}"#,
        ]);
        let api = Api::new("DedeUserID=123; buvid3=fixture".into(), Default::default()).unwrap()
            .with_test_endpoint(endpoint);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            for expected in [Some(19238), Some(0), Some(12345), None, None, None, None] {
                let count = Api::room_online_count(Some(api.clone()), Default::default(), 777, 9).await;
                assert_eq!(count.ok(), expected);
            }
        });
        assert!(!api.login_unverified() && !api.take_login_check());
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 7);
        for request in requests {
            assert!(request.starts_with(&format!("GET {ONLINE_GOLD_RANK}?ruid=9&roomId=777&page=1&pageSize=1&platform=web HTTP/")));
            assert!(!request.contains("DedeUserID") && !request.contains("fixture"));
        }
    }
    #[test]
    fn medal_like_fetches_and_persists_buvid3_and_buvid4_then_reuses_them() {
        let (endpoint, server) = mock_sequence(&[
            r#"{"code":0,"data":{"b_3":"fixture-buvid3","b_4":"fixture-buvid4"}}"#,
            r#"{"code":0,"data":{}}"#,
            r#"{"code":0,"data":{}}"#,
        ]);
        let saved = Arc::new(StdMutex::new(Vec::<String>::new()));
        let capture = saved.clone();
        let api = Api::new("DedeUserID=7; bili_jct=mock".into(), Default::default()).unwrap()
            .with_test_endpoint(endpoint)
            .with_buvid3_saver(move |cookie| { capture.lock().unwrap().push(cookie.to_owned()); Ok(()) });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            api.like_medal(7, 8, 9, 1).await.unwrap();
            api.like_medal(7, 8, 9, 1).await.unwrap();
        });
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].starts_with("GET /x/frontend/finger/spi"));
        assert!(requests[1].starts_with("POST /xlive/app-ucenter/v1/like_info_v3/like/likeReportV3"));
        assert!(requests[2].starts_with("POST /xlive/app-ucenter/v1/like_info_v3/like/likeReportV3"));
        for request in &requests[1..] {
            let cookie = request.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("Cookie").then_some(value.trim())
            }).expect("POST request must carry Cookie");
            assert_eq!(cookie_value(cookie, "DedeUserID"), Some("7"));
            assert_eq!(cookie_value(cookie, "bili_jct"), Some("mock"));
            assert_eq!(cookie_value(cookie, "buvid3"), Some("fixture-buvid3"));
            assert_eq!(cookie_value(cookie, "buvid4"), Some("fixture-buvid4"));
        }
        let saved = saved.lock().unwrap();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].contains("DedeUserID=7") && saved[0].contains("bili_jct=mock") && saved[0].contains("buvid3=fixture-buvid3"));
        assert_eq!(cookie_value(&saved[0], "buvid3"), Some("fixture-buvid3"));
        assert_eq!(cookie_value(&saved[0], "buvid4"), Some("fixture-buvid4"));

        // A newly constructed Api from the persisted DPAPI cookie must reuse both identifiers without another SPI call.
        let saved_cookie = saved[0].clone();
        drop(saved);
        let (endpoint, server) = mock_sequence(&[r#"{"code":0,"data":{}}"#]);
        let rebuilt = Api::new(saved_cookie, Default::default()).unwrap().with_test_endpoint(endpoint);
        runtime.block_on(rebuilt.like_medal(7, 8, 9, 1)).unwrap();
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("POST /xlive/app-ucenter/v1/like_info_v3/like/likeReportV3"));
    }
    #[test]
    fn missing_buvid3_is_not_persisted_or_followed_by_like() {
        let (endpoint, server) = mock_sequence(&[r#"{"code":0,"data":{}}"#]);
        let saved = Arc::new(StdMutex::new(0usize));
        let capture = saved.clone();
        let api = Api::new("DedeUserID=7; bili_jct=mock".into(), Default::default()).unwrap()
            .with_test_endpoint(endpoint)
            .with_buvid3_saver(move |_| { *capture.lock().unwrap() += 1; Ok(()) });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert!(runtime.block_on(api.like_medal(7, 8, 9, 1)).is_err());
        assert_eq!(*saved.lock().unwrap(), 0);
        assert_eq!(server.join().unwrap().len(), 1);
    }
    #[test]
    fn missing_buvid4_does_not_persist_partial_fingerprint_or_send_like() {
        let (endpoint, server) = mock_sequence(&[r#"{"code":0,"data":{"b_3":"fixture-buvid3"}}"#]);
        let saved = Arc::new(StdMutex::new(0usize));
        let capture = saved.clone();
        let api = Api::new("DedeUserID=7; bili_jct=mock".into(), Default::default()).unwrap()
            .with_test_endpoint(endpoint)
            .with_buvid3_saver(move |_| { *capture.lock().unwrap() += 1; Ok(()) });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert!(runtime.block_on(api.like_medal(7, 8, 9, 1)).is_err());
        assert_eq!(*saved.lock().unwrap(), 0);
        assert!(api.buvid3.lock().unwrap().is_none());
        assert!(api.buvid4.lock().unwrap().is_none());
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("GET /x/frontend/finger/spi"));
    }
    #[test]
    fn saved_buvid3_buvid4_skip_spi_and_trace_does_not_receive_either() {
        let (endpoint, server) = mock_sequence(&[r#"{"code":0,"data":{}}"#]);
        let saved_cookie = ["DedeUserID=7", "bili_jct=mock", "buvid3=fixture-buvid3", "buvid4=fixture-buvid4"].join("; ");
        let api = Api::new(saved_cookie.clone(), Default::default()).unwrap()
            .with_test_endpoint(endpoint);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(api.like_medal(7, 8, 9, 1)).unwrap();
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("POST /xlive/app-ucenter/v1/like_info_v3/like/likeReportV3"));
        assert!(requests[0].lines().any(|line| line.contains("buvid3=fixture-buvid3")));

        let (endpoint, server) = mock_sequence(&[r#"{"code":0,"data":{}}"#]);
        let api = Api::new(saved_cookie, Default::default()).unwrap().with_test_endpoint(endpoint);
        runtime.block_on(api.medal_heartbeat(8)).unwrap();
        let request = server.join().unwrap().pop().unwrap();
        assert!(request.starts_with("GET /xlive/rdata-interface/v1/heartbeat/webHeartBeat"));
        let cookie = request.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("Cookie").then_some(value.trim())
        }).expect("TRACE request must carry filtered Cookie");
        assert!(cookie_value(cookie, "buvid3").is_none());
        assert!(cookie_value(cookie, "buvid4").is_none());
    }
    #[test]
    fn buvid3_cookie_value_rejects_cookie_delimiters() {
        for invalid in ["", "a b", "a;b", "a,b", "a\\b", "a\"b", "a\r"] {
            assert!(!valid_cookie_value(invalid), "accepted invalid cookie value: {invalid:?}");
        }
        assert!(valid_cookie_value("fixture-buvid3"));
        assert!(valid_cookie_value("fixture-buvid4"));
        for invalid in ["", "a b", "a;b", "a,b", "a\\b", "a\"b", "a\r"] {
            assert!(!valid_cookie_value(invalid), "accepted invalid b4 value: {invalid:?}");
        }
    }
    #[test]
    fn unauthenticated_like_does_not_fetch_or_persist_buvid3() {
        let api = Api::new("DedeUserID=7".into(), Default::default()).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let error = runtime.block_on(api.like_medal(7, 8, 9, 1)).unwrap_err();
        assert!(error.to_string().contains("缺少CSRF凭据"));
        assert!(api.buvid3.lock().unwrap().is_none());
    }
    #[test]
    fn buvid3_persistence_failure_does_not_update_memory_or_send_like() {
        let (endpoint, server) = mock_sequence(&[r#"{"code":0,"data":{"b_3":"fixture-buvid3","b_4":"fixture-buvid4"}}"#]);
        let api = Api::new("DedeUserID=7; bili_jct=mock".into(), Default::default()).unwrap()
            .with_test_endpoint(endpoint)
            .with_buvid3_saver(|_| bail!("offline saver"));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert!(runtime.block_on(api.like_medal(7, 8, 9, 1)).is_err());
        assert!(api.buvid3.lock().unwrap().is_none());
        assert!(api.buvid4.lock().unwrap().is_none());
        assert_eq!(server.join().unwrap().len(), 1);
    }
    #[test] fn wbi_encoding() { let q = sign_query(&[("foo", "a b!*中".into())], "key", 123); assert!(q.starts_with("foo=a%20b%E4%B8%AD&wts=123&w_rid=")); }
    #[test] fn wbi_key_is_reusable_from_account_validation() {
        let nav=json!({"wbi_img":{"img_url":"https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png","sub_url":"https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"}});
        assert_eq!(wbi_key(&nav).unwrap(),"ea1db124af3c7062474693fa704f4ff8");
        assert!(wbi_key(&json!({})).is_err());
    }
    #[test] fn write_guard_reads_live_state_and_is_not_global() {
        let allowed=Arc::new(AtomicBool::new(true));let flag=allowed.clone();
        let base=Api::new(String::new(),Arc::new(AtomicBool::new(false))).unwrap();
        let guarded=base.with_write_guard(Arc::new(move || {ensure!(flag.load(Ordering::SeqCst),"设置关闭");Ok(())}));
        assert!(guarded.check_write().is_ok());allowed.store(false,Ordering::SeqCst);
        assert!(guarded.check_write().is_err());assert!(base.check_write().is_ok());
    }
    // 对照守卫拒绝、缺少 CSRF、签名 GET 失败和 POST 构造错误：只有进入 POST 发送阶段才置位。
    #[test] fn participation_marker_distinguishes_pre_send_failures() {
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        rt.block_on(async {
            let started=Arc::new(AtomicBool::new(false));
            let base=Api::new("bili_jct=x".into(),Arc::new(AtomicBool::new(false))).unwrap();
            let guarded=base.with_write_started(started.clone()).with_write_guard(Arc::new(||bail!("设置关闭")));
            assert!(guarded.join_red(1,2,3,4).await.is_err());assert!(!started.load(Ordering::Relaxed));
            let missing=Api::new(String::new(),Arc::new(AtomicBool::new(false))).unwrap().with_write_started(started.clone());
            assert!(missing.join_red(1,2,3,4).await.is_err());assert!(!started.load(Ordering::Relaxed));
            // 非法请求头在本地发送阶段失败，不产生真实网络请求。
            let invalid=Api::new("bili_jct=x; invalid=\0".into(),Arc::new(AtomicBool::new(false))).unwrap().with_write_started(started.clone());
            assert!(invalid.join_anchor(3,4,false).await.is_err());assert!(!started.load(Ordering::Relaxed),"signing GET must not mark the participation POST");
            *invalid.gate.lock().await=RequestGate { next: tokio::time::Instant::now(), last: None };
            assert!(invalid.join_red(1,2,3,4).await.is_err());assert!(started.load(Ordering::Relaxed),"failure after POST send starts must remain uncertain");
            assert!(base.write_started.is_none(),"marker must stay local to this attempt");
        });
    }
    #[test] fn paused_during_pacing_does_not_mark_participation_sent() {
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        rt.block_on(async {
            let stop=Arc::new(AtomicBool::new(false));let started=Arc::new(AtomicBool::new(false));
            let api=Api::new("bili_jct=x".into(),stop.clone()).unwrap().with_write_started(started.clone());
            api.gate.lock().await.next=tokio::time::Instant::now()+Duration::from_secs(60);
            let cancel=async {tokio::time::sleep(Duration::from_millis(10)).await;stop.store(true,Ordering::Relaxed);std::future::pending::<()>().await;};
            tokio::select! {
                result=api.join_red(1,2,3,4)=>{assert!(result.is_err());},
                _=cancel=>unreachable!(),
            }
            assert!(!started.load(Ordering::Relaxed));
        });
    }
    // 回环服务先发响应头和一半正文，等客户端发出停止信号后才允许发送剩余部分。
    // 对照同一时点的两种请求，读请求应能取消，写请求应保留标记并得到完整结果。
    fn response_body_pause_case(post:bool) {
        use std::io::Write;
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
        let endpoint=format!("http://{}",listener.local_addr().unwrap());
        let (headers_tx,headers_rx)=tokio::sync::oneshot::channel();
        let (finish_tx,finish_rx)=std::sync::mpsc::channel();
        let server=std::thread::spawn(move||{
            let accept_start=std::time::Instant::now();
            let mut stream=loop {
                match listener.accept() {
                    Ok((stream,_))=>break stream,
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock&&accept_start.elapsed()<Duration::from_secs(3)=>std::thread::sleep(Duration::from_millis(5)),
                    Err(e)=>panic!("mock accept failed: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            crate::test_http::request(&mut stream).unwrap();
            let body=r#"{"code":0,"data":{"accepted":true}}"#;let split=body.len()/2;
            let head=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
            stream.write_all(head.as_bytes()).unwrap();stream.write_all(&body.as_bytes()[..split]).unwrap();stream.flush().unwrap();
            let _=headers_tx.send(());
            if finish_rx.recv_timeout(Duration::from_secs(5)).is_ok() {let _=stream.write_all(&body.as_bytes()[split..]);}
        });
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let outcome=rt.block_on(async {
            let stop=Arc::new(AtomicBool::new(false));let started=Arc::new(AtomicBool::new(false));
            let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(endpoint).with_write_started(started.clone());
            let request=async {if post {api.join_red(1,2,3,4).await}else{api.get(LIVE,"/mock/body",&[]).await}};
            tokio::pin!(request);
            let ready=async {tokio::time::timeout(Duration::from_secs(2),headers_rx).await.context("mock headers timed out")?.context("mock headers channel closed")};
            tokio::select! {result=&mut request=>bail!("request ended before body release: {result:?}"),result=ready=>result?}
            ensure!(tokio::time::timeout(Duration::from_millis(150),&mut request).await.is_err(),"response body must still be pending");
            stop.store(true,Ordering::Relaxed);
            if post {
                ensure!(started.load(Ordering::Relaxed),"POST must retain its sent marker");
                ensure!(tokio::time::timeout(Duration::from_millis(200),&mut request).await.is_err(),"pause must not discard a sent POST response");
                finish_tx.send(()).context("mock body release failed")?;
                let value=tokio::time::timeout(Duration::from_secs(1),&mut request).await.context("POST response body timed out")??;
                ensure!(value["accepted"]==true&&started.load(Ordering::Relaxed),"POST result or sent marker lost after pause");
            }else{
                let error=tokio::time::timeout(Duration::from_secs(1),&mut request).await.context("GET body did not cancel within one second")?.expect_err("paused GET must cancel");
                ensure!(error.to_string()=="监控已暂停"&&!started.load(Ordering::Relaxed),"GET cancellation changed the participation marker: {error}");
            }
            Ok::<_,anyhow::Error>(())
        });
        let _=finish_tx.send(());server.join().unwrap();outcome.unwrap();
    }
    #[test] fn paused_get_cancels_while_reading_response_body() {response_body_pause_case(false);}
    #[test] fn paused_post_preserves_response_body_and_sent_marker() {response_body_pause_case(true);}
    // 人为设置上次放行时刻，让请求已经在等下一时隙，再从另一份客户端副本修改间隔。
    // 核对放行时刻同时满足旧预约与新下限，之后的预约按新间隔计算。
    #[test] fn waiting_clones_observe_gap_increases_and_keep_reserved_gate_on_decrease() {
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        rt.block_on(async {
            for (initial,updated,elapsed) in [(1500,2000,1400),(3000,1500,2800)] {
                let api=Api::new(String::new(),Arc::new(AtomicBool::new(false))).unwrap();
                api.set_request_gap_ms(initial);
                let clone=api.clone();
                let last=tokio::time::Instant::now()-Duration::from_millis(elapsed);
                let reserved=last+Duration::from_millis(initial);
                *api.gate.lock().await=RequestGate { next: reserved, last: Some(last) };
                let update=async {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    clone.set_request_gap_ms(updated);
                    std::future::pending::<()>().await;
                };
                tokio::select! {
                    result=api.pace()=>result.unwrap(),
                    _=update=>unreachable!(),
                }
                let gate=clone.gate.lock().await;
                let admitted=gate.last.unwrap();
                assert!(admitted>=reserved,"decrease must not bypass an existing gate");
                assert!(admitted>=last+Duration::from_millis(updated),"increase must affect the request already waiting");
                assert_eq!(gate.next,admitted+Duration::from_millis(updated));
            }
        });
    }
    // 通过两份克隆交错设置间隔和申请时隙，检查上下限归一化与共享门闩，截止取消也不能推进放行时间。
    #[test] fn cloned_requests_share_gate_and_gap_stays_within_safe_bounds() {
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        rt.block_on(async {
            let api=Api::new(String::new(),Arc::new(AtomicBool::new(false))).unwrap();
            let clone=api.clone();
            api.set_request_gap_ms(0);assert_eq!(clone.request_gap_ms.load(Ordering::Relaxed),100);
            clone.set_request_gap_ms(u64::MAX);assert_eq!(api.request_gap_ms.load(Ordering::Relaxed),10000);
            api.pace().await.unwrap();
            let first=api.gate.lock().await.last.unwrap();
            tokio::select! {
                _=clone.pace()=>panic!("clone bypassed shared gate"),
                _=tokio::time::sleep(Duration::from_millis(20))=>{},
            }
            assert_eq!(api.gate.lock().await.last,Some(first));
            assert!(clone.before(now()).pace().await.is_err());
        });
    }
    #[test] fn stopped_requests_fail_guard() { let flag = Arc::new(AtomicBool::new(true)); assert!(Api::new(String::new(), flag).unwrap().guard().is_err()); }
}
#[cfg(test)]
#[path = "medal_api_tests.rs"]
mod medal_tests;
#[cfg(test)]
#[path = "api_runtime_tests.rs"]
mod runtime_tests;
