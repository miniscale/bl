//! 只处理用户主动发起的 B 站网页登录。二维码、轮询凭据和待确认会话仅留在内存中。
use crate::api::{num, Api};
use anyhow::{bail, ensure, Context, Result};
use qrcode::QrCode;
use reqwest::header::{HeaderMap, ACCEPT, SET_COOKIE};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

#[path = "login_web.rs"]
mod web;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Method { Web, Scan }

const GENERATE: &str = "https://passport.bilibili.com/x/passport-login/web/qrcode/generate";
const POLL: &str = "https://passport.bilibili.com/x/passport-login/web/qrcode/poll";

// 已通过 nav 核验的候选账号；此模块不写盘，由界面在用户确认保存后提交凭据。
pub struct Candidate {
    pub label: String,
    pub session: String,
}

// 工作线程发送的界面状态；Ready 持有会话，Failed 只携带可展示的错误文本。
pub enum Step {
    Loading,
    Web,
    Scan(Arc<QrCode>),
    Confirm,
    Verifying,
    Ready(Candidate),
    Failed(String),
}

// 接收端的存活代表本次登录仍有效；丢弃它会关闭通道，拒收迟到结果并触发取消检查。
pub struct Login {
    pub method: Method,
    pub step: Step,
    events: UnboundedReceiver<Step>,
}

impl Login {
    // 单独线程承载网页 STA 或扫码运行时，避免登录交互阻塞界面事件循环。
    pub fn start(method: Method) -> Result<Self> {
        let (tx, events) = unbounded_channel();
        std::thread::Builder::new().name("account-login".into()).spawn(move || {
            let result = match method {
                Method::Web => web::open(&tx).and_then(|session| run(confirm(&tx, session))),
                Method::Scan => run(async {
                    tokio::select! {
                        _ = tx.closed() => Ok(()),
                        result = scan(&tx) => result,
                    }
                }),
            };
            if let Err(e) = result { let _ = tx.send(Step::Failed(e.to_string())); }
        }).context("无法启动登录任务")?;
        Ok(Self { method, step: Step::Loading, events })
    }

    // 一次排空已到达的状态；发送端提前退出且没有终态时，将中断转成可见失败。
    pub fn update(&mut self) -> bool {
        let mut changed = false;
        while let Ok(step) = self.events.try_recv() {
            self.step = step;
            changed = true;
        }
        if self.events.is_closed() && self.events.is_empty() && !matches!(self.step, Step::Ready(_) | Step::Failed(_)) {
            self.step = Step::Failed("登录中断，请重试".into());
            changed = true;
        }
        changed
    }
}

// 在调用线程建立临时单线程运行时，完成账号异步工作后释放运行时。
pub fn run<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()
        .context("无法启动账号服务")?.block_on(future)
}

// nav 必须明确返回已登录和正 UID；凭据含 DedeUserID 时还须一致，显示名缺失时使用 UID。
pub async fn verify(api: &Api) -> Result<String> {
    let nav = api.nav().await?;
    let uid = num(&nav["mid"]);
    ensure!(nav["isLogin"] == true && uid > 0, "未能确认登录信息");
    api.check_uid(uid)?;
    let name = nav["uname"].as_str().unwrap_or("").trim();
    Ok(if name.is_empty() { format!("UID {uid}") } else { format!("{name} · UID {uid}") })
}

// 不传播带查询串的 HTTP 错误，也不记录登录回复、跳转地址或二维码内容。
async fn passport(req: reqwest::RequestBuilder) -> Result<(Value, HeaderMap)> {
    let mut res = req.header(ACCEPT, "application/json").send().await
        .map_err(|_| anyhow::anyhow!("无法连接 B 站登录服务，请检查网络"))?;
    ensure!(res.status().is_success(), "B 站登录服务暂不可用，请稍后重试");
    const MAX_BYTES: usize = 64 * 1024;
    ensure!(res.content_length().is_none_or(|size| size <= MAX_BYTES as u64), "登录响应过大");
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| anyhow::anyhow!("登录响应中断"))? {
        ensure!(bytes.len().saturating_add(chunk.len()) <= MAX_BYTES, "登录响应过大");
        bytes.extend_from_slice(&chunk);
    }
    let mut body: Value = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("无法识别登录响应"))?;
    ensure!(body["code"] == 0, "B 站未接受登录请求，请稍后重试");
    Ok((body["data"].take(), std::mem::take(res.headers_mut())))
}

// 二维码必须使用官方 HTTPS 路径，且唯一的 qrcode_key 必须等于本次接口下发值。
fn challenge(data: &Value) -> Result<(QrCode, &str)> {
    let key = data["qrcode_key"].as_str().filter(|s| !s.is_empty() && s.len() <= 256).context("登录请求无效")?;
    let raw = data["url"].as_str().context("缺少登录地址")?;
    let url = url::Url::parse(raw).ok().context("登录地址无效")?;
    let official = matches!((url.host_str(), url.path()),
        (Some("account.bilibili.com"), "/h5/account-h5/auth/scan-web") |
        (Some("passport.bilibili.com"), "/h5-app/passport/login/scan"));
    let mut keys = url.query_pairs().filter(|(name, _)| name == "qrcode_key");
    ensure!(official && url.scheme() == "https" && raw.len() <= 512
        && url.username().is_empty() && url.password().is_none() && url.port().is_none()
        && keys.next().is_some_and(|(_, value)| value == key) && keys.next().is_none(),
        "未能核对 B 站扫码地址，请更新客户端");
    Ok((QrCode::new(raw).context("无法生成二维码")?, key))
}

const SESSION_FIELDS: [&str; 3] = ["SESSDATA", "bili_jct", "DedeUserID"];

// 只接收本次登录所需字段，忽略其他站点数据和刷新令牌。
fn issued_session(headers: &HeaderMap) -> Result<String> {
    session_fields(headers.get_all(SET_COOKIE).iter().filter_map(|h| {
        h.to_str().ok()?.split(';').next()?.trim().split_once('=')
    }))
}

// 按固定顺序拼接三个必需字段，重复、缺失或含分隔符的值均拒绝，不保留刷新令牌。
fn session_fields<'a>(fields: impl Iterator<Item = (&'a str, &'a str)>) -> Result<String> {
    let mut pairs = SESSION_FIELDS.map(|_| String::new());
    for (name, value) in fields {
        let Some(index) = SESSION_FIELDS.iter().position(|&key| key == name) else { continue };
        ensure!(pairs[index].is_empty() && !value.is_empty() && value.len() <= 8192
            && value.bytes().all(|b| b.is_ascii_graphic() && b != b';'), "登录凭据格式异常");
        pairs[index] = format!("{name}={value}");
    }
    ensure!(pairs.iter().all(|s| !s.is_empty()), "登录凭据不完整，请重新登录");
    Ok(pairs.join("; "))
}

// 二维码生成后每两秒查询一次，轮询最多三分钟；外层 select 可在界面取消时丢弃整个流程。
async fn scan(tx: &UnboundedSender<Step>) -> Result<()> {
    let client = Api::client_builder().user_agent(concat!("BiliLotteryRust/", env!("CARGO_PKG_VERSION")))
        .https_only(true).build().context("无法初始化登录服务")?;
    let (data, _) = passport(client.get(GENERATE)).await?;
    let (code, key) = challenge(&data)?;
    let _ = tx.send(Step::Scan(Arc::new(code)));
    let session = tokio::time::timeout(Duration::from_secs(180), async {
        let mut scanned = false;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (result, headers) = passport(client.get(POLL).query(&[("qrcode_key", key)])).await?;
            match result["code"].as_i64() {
                Some(86101) => (),
                Some(86090) => {
                    if !scanned { let _ = tx.send(Step::Confirm); scanned = true; }
                }
                Some(86038) => bail!("二维码已过期，请刷新"),
                Some(0) => return issued_session(&headers),
                _ => bail!("扫码未完成，请重新登录"),
            }
        }
    }).await.context("二维码已过期，请刷新")??;
    confirm(tx, session).await
}

// 仅核验候选凭据，不替换原账号；通道关闭时停止等待核验，迟到的 Ready 也不会写盘。
async fn confirm(tx: &UnboundedSender<Step>, session: String) -> Result<()> {
    if tx.send(Step::Verifying).is_err() { return Ok(()); }
    let api = Api::new(session.clone(), Default::default())?;
    let label = tokio::select! {
        _ = tx.closed() => return Ok(()),
        result = verify(&api) => result.map_err(|_| anyhow::anyhow!("无法核验登录账号，原账号未更改，请重试"))?,
    };
    let _ = tx.send(Step::Ready(Candidate { label, session }));
    Ok(())
}

#[cfg(test)]
#[path = "login_request_tests.rs"]
mod request_tests;

#[cfg(test)]
mod tests {
    // URL 与凭据解析使用伪数据；账号健康检查连接本地回环服务器，不接触真实登录服务。
    use super::*;
    use serde_json::json;

    #[test]
    fn qr_matches_official_page_and_only_this_request() {
        let check = |url: &str| challenge(&json!({"url":url, "qrcode_key":"fixture"})).is_ok();
        let current = "https://account.bilibili.com/h5/account-h5/auth/scan-web?qrcode_key=fixture";
        assert!(check(current));
        assert!(check("https://passport.bilibili.com/h5-app/passport/login/scan?qrcode_key=fixture&from=main-web"));
        for invalid in [current.replace("https:", "http:"), current.replace(".com", ".com.invalid"),
            current.replace("fixture", "old"), format!("{current}&qrcode_key=other")] {
            assert!(!check(&invalid));
        }
    }

    #[test]
    fn only_required_session_fields_survive_confirmation() {
        let mut headers = HeaderMap::new();
        for value in ["DedeUserID=7; Path=/", "SESSDATA=fake=a; HttpOnly", "other=ignored"] {
            headers.append(SET_COOKIE, value.parse().unwrap());
        }
        assert!(issued_session(&headers).is_err());
        headers.append(SET_COOKIE, "bili_jct=fixture; Secure".parse().unwrap());
        assert_eq!(issued_session(&headers).unwrap(), "SESSDATA=fake=a; bili_jct=fixture; DedeUserID=7");
        headers.append(SET_COOKIE, "DedeUserID=9".parse().unwrap());
        assert!(issued_session(&headers).is_err());
    }

    #[test]
    fn cancelling_rejects_late_results_and_failures_are_visible() {
        let (tx, events) = unbounded_channel();
        let mut login = Login { method: Method::Scan, step: Step::Loading, events };
        assert!(tx.send(Step::Confirm).is_ok());
        assert!(login.update());
        assert!(matches!(login.step, Step::Confirm));
        drop(login);
        assert!(tx.send(Step::Verifying).is_err());
        let (_, events) = unbounded_channel();
        let mut login = Login { method: Method::Web, step: Step::Loading, events };
        assert!(login.update());
        assert!(matches!(login.step, Step::Failed(_)));
        assert!(!login.update());
    }

    fn mock(api: &Api, body: &'static str) -> Api {
        mock_status(api, "200 OK", body)
    }

    fn mock_status(api: &Api, status: &'static str, body: &'static str) -> Api {
        use std::io::Write;
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", socket.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = socket.accept().unwrap();
            crate::test_http::request(&stream).unwrap();
            write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        api.clone().with_test_endpoint(endpoint)
    }

    #[tokio::test]
    async fn login_errors_share_one_check_and_only_nav_confirms_expiry() {
        let api = Api::new("DedeUserID=7; bili_jct=fixture".into(), Default::default()).unwrap();
        let medal = api.for_medals(Default::default()).unwrap();
        let path = "/x/relation";
        assert!(!api.take_login_check());
        for client in [&api, &medal] {
            assert!(mock(client, r#"{"code":-101}"#).get(crate::api::MAIN, path, &[]).await.is_err());
        }
        assert!(!api.expired());
        assert!(api.take_login_check());
        assert!(!medal.take_login_check());
        let blocked = api.clone().with_test_endpoint("http://127.0.0.1:0".into());
        let err = blocked.post(crate::api::LIVE, "/msg/send", &[]).await.unwrap_err();
        assert!(err.to_string().contains("登录异常"));
        assert!(verify(&mock(&api, r#"{"code":-111}"#)).await.is_err());
        assert!(!api.take_login_check());
        assert!(!api.expired());
        assert!(verify(&mock(&api, r#"{"code":0,"data":{"mid":7,"isLogin":true}}"#)).await.is_ok());
        assert!(mock(&medal, r#"{"code":0}"#).post(crate::api::LIVE, "/msg/send", &[]).await.is_ok());
        assert!(mock(&api, r#"{"code":-111}"#).get(crate::api::MAIN, path, &[]).await.is_err());
        assert!(api.take_login_check());
        assert!(verify(&mock(&api, r#"{"code":-101}"#)).await.is_err());
        assert!(medal.expired());
        assert!(!api.take_login_check());
    }

    #[tokio::test]
    async fn only_business_auth_errors_request_a_check() {
        let api = Api::new("fixture".into(), Default::default()).unwrap();
        for (status, body, check) in [
            ("200 OK", r#"{"code":0}"#, false), ("200 OK", r#"{"code":-400}"#, false),
            ("503 Unavailable", "", false), ("401 Unauthorized", "", true),
            ("200 OK", r#"{"code":-412}"#, false),
        ] {
            let _ = mock_status(&api, status, body).get(crate::api::MAIN, "/x/relation", &[]).await;
            assert_eq!(api.take_login_check(), check, "{status} {body}");
            assert!(!api.take_login_check());
        }
        let other = Api::new("other".into(), Default::default()).unwrap();
        assert!(verify(&mock_status(&other, "401 Unauthorized", "")).await.is_err());
        assert!(!other.take_login_check());
        assert!(!other.expired());
    }

    #[tokio::test]
    async fn explicit_expiry_blocks_writes_until_matching_nav_succeeds() {
        let api = Api::new("DedeUserID=7; bili_jct=fixture".into(), Default::default()).unwrap();
        let old = api.for_medals(Default::default()).unwrap();
        assert!(verify(&mock(&old, r#"{"code":"-101"}"#)).await.is_err());
        assert!(api.expired());
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let blocked = api.clone().with_test_endpoint("http://127.0.0.1:0".into()).with_write_started(started.clone());
        assert!(blocked.post(crate::api::LIVE, "/msg/send", &[]).await.is_err());
        assert!(!started.load(std::sync::atomic::Ordering::Relaxed));
        assert!(verify(&mock(&api, r#"{"code":0,"data":{"mid":9,"isLogin":true}}"#)).await.is_err());
        assert!(api.expired());
        assert_eq!(verify(&mock(&api, r#"{"code":0,"data":{"mid":7,"isLogin":true}}"#)).await.unwrap(), "UID 7");
        assert!(!old.expired());
        assert!(verify(&mock(&old, r#"{"code":0,"data":{"isLogin":false}}"#)).await.is_err());
        assert!(api.expired());
        assert!(!Api::new("new".into(), Default::default()).unwrap().expired());
    }

    #[tokio::test]
    async fn transient_errors_do_not_expire_accounts() {
        let api = Api::new("fixture".into(), Default::default()).unwrap();
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let slow = api.clone().with_test_endpoint(format!("http://{}", socket.local_addr().unwrap()));
        assert!(tokio::time::timeout(Duration::from_millis(50), verify(&slow)).await.is_err());
        assert!(!api.expired());
        for body in ["bad JSON", r#"{"code":0,"data":{}}"#, r#"{"code":-412}"#] {
            assert!(verify(&mock(&api, body)).await.is_err());
            assert!(!api.expired());
        }
        assert!(api.cooldown_seconds() > 0);
    }
}
