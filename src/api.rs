//! 官方 HTTP 接口、账号级限速、风控冷却及 WBI 签名。
//!
//! 同一账号的不同功能共享限速与签名缓存，但独立工作线程使用各自的连接池。
//! 只读请求在停止时可取消；已进入发送阶段的写请求继续等待响应，不自动重试。
use crate::{logging::{LogEvent, RequestKind}, model::{now, Shared}};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}}, time::Duration};
use tokio::sync::Mutex;

pub const LIVE: &str = "https://api.live.bilibili.com";
pub const MAIN: &str = "https://api.bilibili.com";
const TRACE: &str = "https://live-trace.bilibili.com";
const MEDAL_LIKE: &str = "/xlive/app-ucenter/v1/like_info_v3/like/likeReportV3";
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

/// 勋章写入收到明确拒绝。未收到完整的业务结果时不能据此推断写入失败。
#[derive(Debug)]
pub(crate) struct MedalRejected(String);
impl std::fmt::Display for MedalRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for MedalRejected {}

fn business_code(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let raw = value.as_str()?.trim();
        let digits = raw.strip_prefix('-').unwrap_or(raw);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
        raw.parse().ok()
    })
}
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
/// 账号级请求准入时间。锁仅串行分配发送时刻，不覆盖完整的 HTTP 响应过程。
struct RequestGate {
    next: tokio::time::Instant,
    last: Option<tokio::time::Instant>,
}
/// 克隆时共享账号节流状态；使用 with_stop 创建独立工作任务的停止域和连接池。
#[derive(Clone)]
pub struct Api {
    client: reqwest::Client,
    cookie: String,
    gate: Arc<Mutex<RequestGate>>,
    request_gap_ms: Arc<AtomicU64>,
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
    result_check: bool,
    #[cfg(test)]
    test_endpoint: Option<String>,
}
impl Api {
    fn client_builder() -> reqwest::ClientBuilder {
        // 禁止重定向和自动重试，避免凭据发送到重定向目标或重复提交写操作。
        reqwest::Client::builder().timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(8))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36")
            .redirect(reqwest::redirect::Policy::none()).retry(reqwest::retry::never())
            .pool_max_idle_per_host(2)
    }
    pub fn new(cookie: String, stop: Arc<AtomicBool>) -> Result<Self> {
        ensure!(!cookie.contains(['\r', '\n']), "Cookie含非法换行");
        let client = Self::client_builder().build()?;
        Ok(Self { client, cookie, gate: Arc::new(Mutex::new(RequestGate { next: tokio::time::Instant::now(), last: None })),
            request_gap_ms: Arc::new(AtomicU64::new(1500)), key: Arc::new(Mutex::new(None)), cooldown: Arc::new(AtomicU64::new(0)), stop, paused: None, deadline: None, write_guard: None, write_started: None,
            logs: None, result_check: false,
            #[cfg(test)] test_endpoint: None })
    }
    pub fn with_logs(mut self, logs: Shared) -> Self { self.logs = Some(logs); self }
    // 天选发现与开奖使用同一接口，按调用目的分类，不从请求参数推断。
    pub fn for_result_check(mut self) -> Self { self.result_check = true; self }
    fn diagnostic(&self, request: crate::logging::RequestInfo, event: LogEvent, message: impl FnOnce(&crate::model::Config) -> String) {
        if let Some(view) = &self.logs { view.lock().unwrap().event_with_request(event, Some(request), message); }
    }
    #[cfg(test)]
    pub(crate) fn with_test_endpoint(mut self, endpoint:String)->Self {
        self.client=Self::client_builder().no_proxy().build().unwrap();
        self.test_endpoint=Some(endpoint);self.request_gap_ms.store(1,Ordering::Relaxed);self
    }
    /// 截止时间仅用于尚未发送请求的准入检查，不截断已发送 POST 的结果读取。
    pub fn before(&self, end: u64) -> Self { let mut copy = self.clone(); copy.deadline = Some(end); copy }
    // 独立任务重建连接池，避免一个运行时关闭时破坏另一个运行时的在途响应。
    // 账号限速、签名口令和冷却仍共享；旧任务的截止时间与写保护不继承。
    pub fn with_stop(&self, stop: Arc<AtomicBool>) -> Result<Self> {
        let builder = Self::client_builder();
        #[cfg(test)]
        let builder = if self.test_endpoint.is_some() { builder.no_proxy() } else { builder };
        let mut copy = self.clone(); copy.stop = stop; copy.paused = None;
        copy.client = builder.build()?;
        copy.deadline = None; copy.write_guard = None; copy.write_started = None; Ok(copy)
    }
    pub fn with_pause(&self, paused: Arc<AtomicBool>) -> Self {
        let mut copy = self.clone(); copy.paused = Some(paused); copy
    }
    pub fn with_write_guard(&self, guard: Arc<dyn Fn() -> Result<()> + Send + Sync>) -> Self {
        let mut copy = self.clone(); copy.write_guard = Some(guard); copy
    }
    // 标记只作用于单次参与尝试；签名所需的 GET 不会把参与标记为已发送。
    pub fn with_write_started(&self, started: Arc<AtomicBool>) -> Self {
        let mut copy = self.clone(); copy.write_started = Some(started); copy
    }
    fn check_write(&self) -> Result<()> {
        self.guard()?;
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
    /// 停止、风控及固定截止时间均在排队和发送前重复检查。
    fn guard(&self) -> Result<()> {
        ensure!(!self.stop.load(Ordering::Relaxed), "监控已暂停，取消未发送的请求");
        ensure!(self.cooldown_seconds() == 0, "接口风控冷却中，稍后自动恢复");
        ensure!(self.deadline.is_none_or(|end| now() < end), "抽奖已结束，取消请求");
        Ok(())
    }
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
        self.request_gap_ms.store(gap.clamp(1500,10000), Ordering::Relaxed);
    }
    /// 为所有共享此账号门闩的请求分配最早发送时间，等待期间响应热更新和停止。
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
                // 勋章任务暂停时跳出内层循环释放门闩，其他抽奖监控请求仍可继续排队。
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
                tokio::select! { _ = tokio::time::sleep_until(wake) => {}, _ = self.cancelled() => bail!("监控已暂停") }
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
    async fn request(&self, encoding: Encoding<'_>, base: &str, path: &str, params: &[(&str, String)]) -> Result<Value> {
        let post = encoding != Encoding::Query;
        // 凭据请求只允许固定官方域名；埋点域仅开放所需的只读心跳路径。
        ensure!(([LIVE, MAIN].contains(&base) || base == TRACE && path == "/xlive/rdata-interface/v1/heartbeat/webHeartBeat" && !post) && path.starts_with('/'), "拒绝未知接口地址");
        if post { ensure!(cookie_value(&self.cookie, "bili_jct").is_some_and(|s| !s.is_empty()), "缺少CSRF凭据，请重新登录"); }
        let joining = post && matches!(path, ANCHOR_JOIN | RED_DRAW);
        let lottery_write = joining || post && matches!(path, FOLLOW_SENDER | "/x/relation/modify");
        let kind = if post { RequestKind::Write } else if self.result_check { RequestKind::Result } else { RequestKind::Poll };
        let action = request_label(path, kind);
        static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
        let request = crate::logging::RequestInfo {
            id: NEXT_REQUEST.fetch_add(1, Ordering::Relaxed), kind, fields: params.len(),
            endpoint: diagnostic_endpoint(path),
            encoding: match encoding {
                Encoding::Query => "GET · 查询字符串",
                Encoding::Form => "POST · 表单",
                Encoding::SignedForm(_) => "POST · 签名查询串与表单",
                Encoding::Multipart => "POST · 分段表单",
            },
        };
        let queued = std::time::Instant::now();
        let admission = self.pace().await;
        let wait = queued.elapsed().as_millis();
        if wait > 0 {
            self.diagnostic(request, LogEvent::Queue(kind), |_| format!("{action} · 排队 {wait} 毫秒 · {}", if admission.is_ok() { "已放行" } else { "已取消" }));
        }
        admission?;
        let mut p: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        if post {
            let csrf = cookie_value(&self.cookie, "bili_jct").unwrap_or("");
            p.push(("csrf".into(), csrf.into()));
            // 与勋章墙脚本的 likeReportV3 表单保持一致；该接口只发送 csrf，
            // 不附加其他 POST 接口使用的 csrf_token。
            if path != MEDAL_LIKE { p.push(("csrf_token".into(), csrf.into())); }
            if lottery_write { p.push(("visit_id".into(), String::new())); }
        }
        let url = format!("{base}{path}");
        #[cfg(test)]
        let url = self.test_endpoint.as_ref().map(|base|format!("{base}{path}")).unwrap_or(url);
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
        let req = req.header("Cookie", &self.cookie).header("Referer", "https://live.bilibili.com/")
            .header("Origin", "https://live.bilibili.com");
        self.diagnostic(request, LogEvent::Start(kind), |_| format!("{} {action} · 准备请求", if post { "POST" } else { "GET" }));
        // 先结束日志锁等待，再执行发送前的最终检查。
        if post { self.check_write()?; } else { self.guard()?; }
        let started_at = std::time::Instant::now();
        let future = async {
            // 发送前检查已通过。此后即使本地发送失败，也保守视为参与结果未知。
            // started 不证明网络已发包；它定义的是不能再自动重提的保守边界。
            if post { if let Some(started) = &self.write_started { started.store(true, Ordering::Relaxed); } }
            req.send().await
        };
        // 已进入发送阶段的写请求不因停止信号被丢弃，仍等待响应或请求自身报错。
        let response = if post { future.await } else {
            tokio::select! { response = future => response, _ = self.cancelled() => bail!("监控已暂停") }
        };
        if let Ok(res) = &response {
            if [429, 412].contains(&res.status().as_u16()) { self.cooldown.store(now() + 300, Ordering::Relaxed); }
        }
        self.diagnostic(request, LogEvent::End(kind), |_| {
            let status = response.as_ref().map_or_else(|_| "未收到响应".to_owned(), |res| format!("HTTP {}", res.status().as_u16()));
            format!("{action} · {status} · {} 毫秒", started_at.elapsed().as_millis())
        });
        let mut res = response.map_err(|error| {
            #[cfg(test)]
            if self.test_endpoint.is_some(){return anyhow::anyhow!("mock request: {error:?}");}
            let _=error;
            anyhow::anyhow!(if post { "提交网络异常，结果未知；不自动重提" } else { "网络连接失败或超时" })
        })?;
        ensure!(res.status().is_success(), "HTTP {}", res.status().as_u16());
        if let (MEDAL_LIKE, Some(risk @ ("1" | "2"))) = (path, res.headers().get("x-rid-result").and_then(|v| v.to_str().ok())) {
            self.cooldown.store(now() + 300, Ordering::Relaxed);
            return Err(MedalRejected(format!("点赞触发风控（x-rid-result={risk}），账号进入5分钟冷却")).into());
        }
        let mut bytes = Vec::new();
        loop {
            // 停止需同时取消 GET 的正文读取；POST 继续读取，直到完成、超时或其他错误。
            let chunk = if post { res.chunk().await } else {
                tokio::select! { chunk = res.chunk() => chunk, _ = self.cancelled() => bail!("监控已暂停") }
            };
            let Some(chunk) = chunk.map_err(|_| anyhow::anyhow!("读取响应中断，结果可能未知"))? else { break; };
            ensure!(bytes.len() + chunk.len() <= 2 * 1024 * 1024, "接口响应超过2MiB限制"); bytes.extend_from_slice(&chunk);
        }
        let mut body: Value = serde_json::from_slice(&bytes).context("接口响应不是有效JSON")?;
        let code = business_code(&body["code"]).context("响应缺少code或格式无效")?;
        if [-412, -509, -352, -799, 429].contains(&code) { self.cooldown.store(now() + 300, Ordering::Relaxed); }
        self.diagnostic(request, LogEvent::Response(kind), |cfg| {
            let shape = response_shape(&body["data"], cfg.log_response_summary);
            format!("{action} · 业务码 {code} · {} 字节 · {shape}", bytes.len())
        });
        // 错误不携带原始响应或Cookie；只展示服务端的简短提示，帮助解释参与失败。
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
            if post && matches!(path, MEDAL_LIKE | "/msg/send") { return Err(MedalRejected(detail).into()); }
            anyhow::bail!(detail);
        }
        Ok(body["data"].take())
    }
    pub async fn nav(&self) -> Result<Value> {
        // 登录校验顺便预热签名缓存；缺少口令不影响返回登录信息，签名时仍会严格校验。
        let nav = self.get(MAIN, "/x/web-interface/nav", &[]).await?;
        if let Ok(key) = wbi_key(&nav) { *self.guarded_lock(&self.key).await? = Some((now(), key)); }
        Ok(nav)
    }
    pub async fn room_base_info(&self, rooms: &[u64]) -> Result<Value> {
        ensure!(!rooms.is_empty() && rooms.len() <= 50, "房间批量查询范围1–50");
        let mut params: Vec<_> = rooms.iter().map(|id| ("room_ids", id.to_string())).collect();
        params.push(("req_biz", "web_room_componet".into()));
        self.get(LIVE, "/xlive/web-room/v1/index/getRoomBaseInfo", &params).await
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
        ensure!(uid > 0 && room > 0 && anchor > 0 && (300..=305).contains(&clicks), "点赞参数无效");
        self.check_uid(uid)?;
        self.post(LIVE, MEDAL_LIKE, &[("click_time", clicks.to_string()), ("room_id", room.to_string()),
            ("anchor_id", anchor.to_string()), ("uid", uid.to_string())]).await?;
        Ok(())
    }
    /// 任务弹幕使用 multipart 编码；顶层 code 成功后仍检查内容级拒绝提示。
    pub async fn medal_danmaku(&self, room: u64, message: &str) -> Result<()> {
        ensure!(room > 0, "房间号无效"); crate::medal::validate_message(message)?;
        let data = self.request(Encoding::Multipart, LIVE, "/msg/send", &[
            ("bubble", "0".into()), ("msg", message.into()), ("color", "16777215".into()),
            ("mode", "1".into()), ("room_type", "0".into()), ("jumpfrom", "0".into()),
            ("reply_mid", "0".into()), ("reply_attr", "0".into()), ("replay_dmid", "".into()),
            ("statistics", r#"{"appId":100,"platform":5}"#.into()), ("reply_type", "0".into()),
            ("reply_uname", "".into()), ("data_extend", r#"{"trackid":"-99998"}"#.into()),
            ("fontsize", "25".into()), ("rnd", now().to_string()), ("roomid", room.to_string())]).await?;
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
            let nav = self.get(MAIN, "/x/web-interface/nav", &[]).await?;
            *cache = Some((now(), wbi_key(&nav)?));
        }
        Ok(sign_query(params, &cache.as_ref().unwrap().1, now()))
    }
    pub async fn danmu_info(&self, room: u64) -> Result<Value> {
        let query = self.signed(&[("id", room.to_string()), ("type", "0".into())]).await?;
        let decoded: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
        let refs: Vec<(&str, String)> = decoded.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        self.get(LIVE, "/xlive/web-room/v1/index/getDanmuInfo", &refs).await
    }
    pub async fn join_red(&self, uid: u64, anchor: u64, room: u64, id: u64) -> Result<Value> {
        ensure!([uid,anchor,room,id].iter().all(|n|*n>0), "红包参与参数缺失");
        self.check_uid(uid)?;
        self.post(LIVE, RED_DRAW, &[
            ("uid",uid.to_string()),("ruid",anchor.to_string()),("room_id",room.to_string()),("lot_id",id.to_string()),
            ("spm_id","live.live-room-detail.red-envelope.extract".into()),("jump_from","".into()),("session_id","".into()),
            ("statistics",json!({"appId":0,"platform":3,"version":"","abtest":""}).to_string())]).await
    }
    pub async fn anchor_check(&self, room: u64) -> Result<Value> {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
        self.get(LIVE, "/xlive/lottery-interface/v1/Anchor/Check", &[("roomid", room.to_string()), ("_", stamp.to_string())]).await
    }
    pub async fn award_history(&self, page: u64) -> Result<Value> {
        ensure!((1..=3).contains(&page), "天选记录页码无效");
        self.get(LIVE, AWARD_RECORD, &[("page", page.to_string())]).await
    }
    pub async fn join_anchor(&self, room: u64, id: u64, follow: bool) -> Result<Value> {
        ensure!(room>0&&id>0,"天选参与参数缺失");
        let mut params = vec![("id", id.to_string()), ("room_id", room.to_string()), ("platform", "pc".into()),
            ("spm_id", "444.8.interaction.anchor_draw_auto".into()), ("jump_from_str", "".into()), ("session_id", "".into()),
            ("live_statistics", json!({"pc_client":"pink","jumpfrom":"-99998","room_category":"0","lottery_id":id,"lottery_type":1,"trackid":"-99998"}).to_string())];
        if follow { params.push(("follow", "true".into())); }
        // 与脚本的 POST 分包一致，业务字段只进表单，签名只在 URL 中出现。
        let query = self.signed(&[]).await?;
        self.request(Encoding::SignedForm(&query), LIVE, ANCHOR_JOIN, &params).await
    }
}
// 只返回已知的静态路径。动态路径、参数、签名和响应值不能进入诊断。
fn diagnostic_endpoint(path: &str) -> Option<&'static str> {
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

fn request_label(path: &str, kind: RequestKind) -> &'static str {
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
pub fn sign_query(params: &[(&str, String)], mix: &str, ts: u64) -> String {
    let mut map: BTreeMap<String, String> = params.iter().map(|(k, v)| (k.to_string(), v.chars().filter(|c| !"!'()*".contains(*c)).collect())).collect();
    map.insert("wts".into(), ts.to_string());
    let query = map.iter().map(|(k, v)| format!("{}={}", encode_component(k), encode_component(v))).collect::<Vec<_>>().join("&");
    format!("{query}&w_rid={:x}", md5::compute(format!("{query}{mix}")))
}
// 使用本地回环服务或发送前失败验证限速、取消和提交边界，不访问真实账号接口。
#[cfg(test)] mod tests {
    use super::*;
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
    #[test] fn cookie_parse() { assert_eq!(cookie_value("a=x; bili_jct=abc; SESSDATA=a=b", "SESSDATA"), Some("a=b")); }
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
    fn response_body_pause_case(post:bool) {
        use std::io::{Read,Write};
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
            let mut input=Vec::new();let mut buffer=[0;4096];
            let header_end=loop {
                if let Some(end)=input.windows(4).position(|part|part==b"\r\n\r\n") {break end+4;}
                let count=stream.read(&mut buffer).unwrap();assert!(count>0&&input.len()<65536);input.extend_from_slice(&buffer[..count]);
            };
            let content_length=String::from_utf8_lossy(&input[..header_end]).lines().find_map(|line|{
                let (key,value)=line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length").then(||value.trim().parse::<usize>().unwrap())
            }).unwrap_or(0);
            while input.len()<header_end+content_length {let count=stream.read(&mut buffer).unwrap();assert!(count>0);input.extend_from_slice(&buffer[..count]);}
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
    #[test] fn cloned_requests_share_gate_and_gap_stays_within_safe_bounds() {
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        rt.block_on(async {
            let api=Api::new(String::new(),Arc::new(AtomicBool::new(false))).unwrap();
            let clone=api.clone();
            api.set_request_gap_ms(0);assert_eq!(clone.request_gap_ms.load(Ordering::Relaxed),1500);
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
