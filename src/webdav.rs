//! 独立 WebDAV 客户端。配置整体使用 DPAPI；错误不包含服务器正文、URL 或凭据。
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io::Read, net::Ipv6Addr, path::Path, time::Duration};
use url::Url;

const MAX_BACKUP: usize = 256 * 1024 * 1024;
const MAX_XML: usize = 1024 * 1024;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Config {
    pub directory: String,
    pub username: String,
    pub password: String,
    pub automatic: bool,
}

// 禁止派生 Debug，包含用户名、路径在内的连接信息都不进入日志。
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebDavConfig").field("automatic", &self.automatic).finish_non_exhaustive()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Stored {
    pub config: Config,
    pub last_success: Option<String>,
    #[serde(default)]
    pub options_hash: Option<String>,
}

impl Config {
    /// Validate persisted fields while keeping old HTTP configurations editable.
    pub(crate) fn parse_endpoint(&self) -> Result<Url> {
        let raw = self.directory.trim();
        ensure!(!raw.is_empty() && raw.len() <= 8192, "请输入有效的 WebDAV 目录 URL（最多 8192 字节）");
        ensure!(!raw.chars().any(|c| c.is_control() || c == '\\'), "WebDAV URL 不能包含控制字符或反斜杠");
        let mut url = Url::parse(raw).map_err(|_| anyhow::anyhow!("WebDAV 目录 URL 格式无效"))?;
        ensure!(matches!(url.scheme(), "http" | "https") && url.host_str().is_some(), "WebDAV URL 必须使用 http 或 https 并包含服务器地址");
        ensure!(url.username().is_empty() && url.password().is_none(), "请在单独的用户名和密码框填写凭据，URL 不能包含凭据");
        ensure!(url.query().is_none() && url.fragment().is_none(), "WebDAV 目录 URL 不能包含查询参数或片段");
        // Url 会折叠点路径，因此必须在解析前检查原始路径；逐段解码一次，拒绝编码的路径分隔符。
        let rest = raw.split_once("://").context("WebDAV URL 必须包含 ://")?.1;
        ensure!(!rest.split('/').next().unwrap_or("").contains('@'), "WebDAV URL 不能包含凭据分隔符，请使用独立的用户名和密码框");
        let raw_path = rest.find('/').map(|i| &rest[i..]).unwrap_or("");
        for part in raw_path.split('/') {
            let decoded = decode_segment(part)?;
            ensure!(decoded != "." && decoded != ".." && !decoded.chars().any(|c| c.is_control() || c == '/' || c == '\\'), "WebDAV 目录包含不安全的相对路径或编码分隔符");
        }
        ensure!(self.username.len() <= 1024 && !self.username.contains(':') && !self.username.chars().any(char::is_control), "WebDAV 用户名最多 1024 字节，不能包含冒号或控制字符");
        ensure!(self.password.len() <= 4096 && !self.password.chars().any(char::is_control), "WebDAV 密码最多 4096 字节，不能包含控制字符");
        ensure!(!self.username.is_empty() || self.password.is_empty(), "填写密码时也需要填写用户名");
        if !url.path().ends_with('/') {
            url.path_segments_mut().map_err(|_| anyhow::anyhow!("WebDAV URL 不能作为目录"))?.push("");
        }
        Ok(url)
    }

    /// Network and save policy: HTTPS everywhere except literal IP loopback HTTP.
    pub fn endpoint(&self) -> Result<Url> {
        let url = self.parse_endpoint()?;
        ensure!(url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url)),
            "WebDAV 网络操作仅允许 HTTPS；HTTP 只允许 IPv4 回环地址或 IPv6 ::1");
        Ok(url)
    }
}

fn is_loopback(url: &Url) -> bool {
    matches!(url.host(), Some(url::Host::Ipv4(address)) if address.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(address)) if address == Ipv6Addr::LOCALHOST)
}

fn decode_segment(part: &str) -> Result<String> {
    let mut bytes = Vec::with_capacity(part.len());
    let mut source = part.bytes();
    while let Some(b) = source.next() {
        if b == b'%' {
            let h = source.next().and_then(|c| (c as char).to_digit(16));
            let l = source.next().and_then(|c| (c as char).to_digit(16));
            let (h, l) = h.zip(l).context("WebDAV URL 的百分号编码无效")?;
            bytes.push((h * 16 + l) as u8);
        } else { bytes.push(b); }
    }
    String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("WebDAV URL 路径必须为有效 UTF-8"))
}

pub(crate) fn load(dir: &Path) -> Result<Option<Stored>> {
    let Some(bytes) = crate::store::read_limited(&dir.join("webdav.dpapi"), 64 * 1024)? else { return Ok(None); };
    let plain = crate::store::crypt(&bytes, false).context("无法解密 WebDAV 配置，请使用保存它的 Windows 用户")?;
    let saved: Stored = serde_json::from_slice(&plain).map_err(|_| anyhow::anyhow!("WebDAV 配置格式无效；原文件已保留"))?;
    saved.config.parse_endpoint().context("已保存的 WebDAV 配置无效；原文件已保留")?;
    Ok(Some(saved))
}

pub(crate) fn save(dir: &Path, stored: &Stored) -> Result<()> {
    stored.config.endpoint()?;
    let encrypted = crate::store::crypt(&serde_json::to_vec(stored)?, true).context("WebDAV 配置加密失败")?;
    fs::create_dir_all(dir).context("创建 WebDAV 配置目录失败")?;
    crate::store::atomic_write(&dir.join("webdav.dpapi"), &encrypted)
}

pub(crate) fn remote_url(config: &Config, name: &str) -> Result<Url> {
    ensure!(!name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\']) && !name.chars().any(char::is_control), "远端备份文件名无效");
    let mut url = config.endpoint()?;
    url.path_segments_mut().map_err(|_| anyhow::anyhow!("WebDAV URL 不能作为目录"))?.pop_if_empty().push(name);
    Ok(url)
}

pub(crate) fn client(config: &Config, timeout: Duration) -> Result<reqwest::Client> {
    let endpoint = config.endpoint()?;
    let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10)).timeout(timeout);
    let builder = if endpoint.scheme() == "http" { builder.no_proxy() } else { builder };
    builder
        .build().map_err(|_| anyhow::anyhow!("无法初始化 WebDAV 网络服务"))
}

fn network_error(error: reqwest::Error) -> anyhow::Error {
    anyhow::anyhow!(if error.is_timeout() { "WebDAV 请求超时，请检查服务器与网络" }
        else if error.is_connect() { "无法连接 WebDAV 服务器，请检查地址、TLS 证书和网络" }
        else { "WebDAV 网络请求失败，请检查服务器与网络" })
}

fn status(code: reqwest::StatusCode) -> Result<()> {
    if code.is_success() { return Ok(()); }
    let reason = match code.as_u16() {
        301..=399 => "服务器要求重定向；为保护凭据已拒绝，请填写最终目录地址",
        401 => "认证失败，请检查用户名和密码",
        403 => "服务器拒绝访问，请检查目录权限",
        404 => "目录不存在，请先在服务器创建目录",
        405 | 501 => "服务器不支持所需的 WebDAV 方法",
        409 => "目标目录冲突或父目录不存在",
        412 => "同名远端文件已存在，未覆盖，请重试创建新副本",
        413 => "服务器拒绝该备份大小",
        423 => "远端目录或文件被锁定",
        429 => "服务器限流，请稍后重试",
        500..=599 => "WebDAV 服务器内部错误，请稍后重试",
        _ => "服务器未接受本次操作",
    };
    anyhow::bail!("WebDAV HTTP {}：{reason}", code.as_u16())
}

fn authenticate(request: reqwest::RequestBuilder, config: &Config) -> reqwest::RequestBuilder {
    if config.username.is_empty() { request } else { request.basic_auth(&config.username, Some(&config.password)) }
}

pub(crate) fn test_connection(config: &Config) -> Result<()> {
    run(async {
        let endpoint = config.endpoint()?;
        let request = client(config, Duration::from_secs(30))?.request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), endpoint.clone())
            .header("Depth", "0").header("Content-Type", "application/xml; charset=utf-8")
            .body("<?xml version=\"1.0\" encoding=\"utf-8\"?><d:propfind xmlns:d=\"DAV:\"><d:prop><d:resourcetype/></d:prop></d:propfind>");
        let mut response = authenticate(request, config).send().await.map_err(network_error)?;
        status(response.status())?;
        ensure!(response.status().as_u16() == 207, "服务器未返回 WebDAV 多状态响应，无法确认目录");
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            ensure!(bytes.len() + chunk.len() <= MAX_XML, "WebDAV 目录响应超过 1 MiB 限制");
            bytes.extend_from_slice(&chunk);
        }
        let xml = String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("WebDAV 目录响应不是有效 UTF-8 XML"))?;
        ensure!(is_collection(&xml, &endpoint).unwrap_or(false), "未确认目标为可访问的 WebDAV 目录集合，请检查目录 URL 与读取权限");
        Ok(())
    })
}

// 使用 Windows XML DOM 的真正 XML 解析器；拒绝 DTD/外部实体，限制深度。
// 按 DAV: 命名空间、目标 href、成功 propstat 和 collection 四项检查，不能被注释或子目录的标签误判。
fn is_collection(xml: &str, endpoint: &Url) -> Result<bool> {
    use windows::Data::Xml::Dom::{XmlDocument, XmlLoadSettings};
    let settings = XmlLoadSettings::new()?;
    settings.SetProhibitDtd(true)?;
    settings.SetResolveExternals(false)?;
    settings.SetMaxElementDepth(32)?;
    let doc = XmlDocument::new()?;
    doc.LoadXmlWithSettings(&xml.into(), &settings)?;
    let responses = doc.SelectNodes(&"/*[local-name()='multistatus' and namespace-uri()='DAV:']/*[local-name()='response' and namespace-uri()='DAV:']".into())?;
    for i in 0..responses.Length()? {
        let response = responses.Item(i)?;
        let href = response.SelectSingleNode(&"*[local-name()='href' and namespace-uri()='DAV:']".into())?.InnerText()?.to_string();
        let Ok(mut target) = endpoint.join(href.trim()) else { continue; };
        if !target.path().ends_with('/') { target.path_segments_mut().map_err(|_| anyhow::anyhow!("无效 href"))?.push(""); }
        if target != *endpoint { continue; }
        let props = response.SelectNodes(&"*[local-name()='propstat' and namespace-uri()='DAV:']".into())?;
        for p in 0..props.Length()? {
            let prop = props.Item(p)?;
            let status = prop.SelectSingleNode(&"*[local-name()='status' and namespace-uri()='DAV:']".into())?.InnerText()?.to_string();
            let mut parts = status.split_whitespace();
            let http = parts.next().unwrap_or("").starts_with("HTTP/");
            let success = parts.next().and_then(|s| s.parse::<u16>().ok()).is_some_and(|s| (200..300).contains(&s));
            let collection = prop.SelectNodes(&"*[local-name()='prop' and namespace-uri()='DAV:']/*[local-name()='resourcetype' and namespace-uri()='DAV:']/*[local-name()='collection' and namespace-uri()='DAV:']".into())?;
            if http && success && collection.Length()? > 0 { return Ok(true); }
        }
    }
    Ok(false)
}

fn run<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()
        .context("无法启动 WebDAV 后台服务")?.block_on(future)
}

pub(crate) fn upload(config: &Config, dir: &Path, local: &Path) -> Result<String> {
    let id = local.file_name().and_then(|s| s.to_str()).context("本地备份文件名无效")?;
    ensure!(local == dir.join("backups").join(id), "只允许上传本机备份目录中的副本");
    crate::database::backups::restore_preview(dir, id).context("上传前校验本地独立备份失败")?;
    // 明确的内存上限；take 也防止文件在 metadata 检查后增长。不会无界读取主库。
    let file = fs::File::open(local).context("读取本地备份失败")?;
    ensure!(file.metadata()?.len() <= MAX_BACKUP as u64, "WebDAV 上传暂支持不超过 256 MiB 的备份；本地备份已保留");
    let mut bytes = Vec::new();
    file.take(MAX_BACKUP as u64 + 1).read_to_end(&mut bytes).context("读取本地备份失败")?;
    ensure!(bytes.len() <= MAX_BACKUP, "WebDAV 上传暂支持不超过 256 MiB 的备份；本地备份已保留");
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let name = format!("bili-{stamp}-{}-{id}", std::process::id());
    put(config, &name, bytes, Duration::from_secs(120))?;
    Ok(name)
}

fn put(config: &Config, name: &str, bytes: Vec<u8>, timeout: Duration) -> Result<()> {
    run(async {
        let request = client(config, timeout)?.put(remote_url(config, name)?)
            .header("If-None-Match", "*").header("Content-Type", "application/vnd.sqlite3").body(bytes);
        let response = authenticate(request, config).send().await.map_err(network_error)?;
        status(response.status())?;
        ensure!(matches!(response.status().as_u16(), 200 | 201 | 204), "WebDAV 未明确确认文件已写入");
        Ok(())
    })
}

#[cfg(test)]
#[path="webdav_transport_tests.rs"]
mod transport_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader, Write}, net::TcpListener, path::PathBuf, sync::mpsc, thread};
    use base64::Engine as _;

    pub(crate) struct Sandbox(pub PathBuf);
    impl Sandbox {
        pub fn new() -> Self {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("bili-webdav-{}-{stamp}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Sandbox { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    // 二进制请求读取器保留 BufReader 预取字节，按 Content-Length 精确读取 SQLite 正文。
    pub(crate) fn fixture(code: u16, body: &str, delay: Duration) -> (Config, mpsc::Receiver<(String, Vec<u8>)>, thread::JoinHandle<()>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let body = body.to_owned();
        let worker = thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut input = BufReader::new(socket.try_clone().unwrap());
            let mut header = String::new();
            loop {
                let mut line = String::new();
                assert!(input.read_line(&mut line).unwrap() > 0);
                let last = line == "\r\n";
                header.push_str(&line);
                if last { break; }
                assert!(header.len() < 65536);
            }
            let size = header.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
            }).unwrap_or(0);
            let mut bytes = vec![0; size];
            input.read_exact(&mut bytes).unwrap();
            let _ = tx.send((header, bytes));
            thread::sleep(delay);
            let _ = write!(socket, "HTTP/1.1 {code} Fixture\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nLocation: http://127.0.0.1:9/leaked\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        (Config { directory: format!("http://{address}/目录%20空格/%25/"), username: "account".into(), password: "secret-not-in-errors".into(), automatic: false }, rx, worker)
    }

    fn xml(href: &str, status: &str, resource: &str) -> String {
        format!("<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype>{resource}</d:resourcetype></d:prop><d:status>{status}</d:status></d:propstat></d:response></d:multistatus>")
    }

    #[test]
    fn url_validation_and_child_encoding_preserve_existing_directory() {
        let config = Config { directory: "https://example.test/中文 空格/%25/子目录".into(), ..Default::default() };
        assert_eq!(config.endpoint().unwrap().as_str(), "https://example.test/%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC/%25/%E5%AD%90%E7%9B%AE%E5%BD%95/");
        let url = remote_url(&config, "备份 100%.db").unwrap();
        assert!(url.as_str().ends_with("/%E5%AD%90%E7%9B%AE%E5%BD%95/%E5%A4%87%E4%BB%BD%20100%25.db"));
        for directory in ["file:///c:/temp", "ftp://host/path", "https://user:pass@host/", "https://user@host/", "https://host/path?secret=1", "https://host/path#frag", "https://host/a/../b", "https://host/%2e%2e/b", "https://host/a%2fb/", "https://host/a%5cb/", "https://host/bad%", "https://host/bad%00", "https://host/a\\b/", "../relative", "https:///", "https://host/%ff"] {
            assert!(Config { directory: directory.into(), ..Default::default() }.endpoint().is_err(), "accepted {directory}");
        }
        for username in ["a:b".to_owned(), "a\nb".into(), "a".repeat(1025)] {
            assert!(Config { username, ..config.clone() }.endpoint().is_err());
        }
        assert!(Config { password: "a".repeat(4097), ..config.clone() }.endpoint().is_err());
        assert!(Config { password: "a\rb".into(), ..config.clone() }.endpoint().is_err());
        assert!(!format!("{config:?}").contains("example"));
    }

    #[test]
    fn propfind_requires_target_successful_collection_not_html_comments_or_other_namespace() {
        let endpoint = Url::parse("http://example.test/dir/").unwrap();
        assert!(is_collection(&xml("/dir/", "HTTP/1.1 200 OK", "<d:collection/>"), &endpoint).unwrap());
        for body in [
            xml("/another/", "HTTP/1.1 200 OK", "<d:collection/>"),
            xml("/dir/", "HTTP/1.1 403 Forbidden", "<d:collection/>"),
            xml("/dir/", "HTTP/1.1 200 OK", "<!--<d:collection/>-->"),
            xml("/dir/", "HTTP/1.1 200 OK", "<collection xmlns=\"other\"/>"),
            "<html>WebDAV <collection/></html>".into(),
            "<!DOCTYPE x [<!ENTITY a SYSTEM 'file:///private'>]><x>&a;</x>".into(),
            "<broken".into(),
        ] { assert!(!is_collection(&body, &endpoint).unwrap_or(false)); }
        let body = xml("/%E7%9B%AE%E5%BD%95%20%E7%A9%BA%E6%A0%BC/%25/", "HTTP/1.1 200 OK", "<d:collection/>");
        let (config, requests, worker) = fixture(207, &body, Duration::ZERO);
        test_connection(&config).unwrap();
        let (header, bytes) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let lower = header.to_ascii_lowercase();
        assert!(header.starts_with("PROPFIND /%E7%9B%AE%E5%BD%95%20%E7%A9%BA%E6%A0%BC/%25/ HTTP/1.1"));
        assert!(lower.contains("depth: 0\r\n") && !lower.contains("cookie:"));
        let auth = base64::engine::general_purpose::STANDARD.encode("account:secret-not-in-errors");
        assert!(header.contains(&format!("Basic {auth}")));
        assert!(String::from_utf8(bytes).unwrap().contains("resourcetype"));
        worker.join().unwrap();
    }

    #[test]
    fn upload_uses_independent_valid_sqlite_bytes_and_conditional_unique_put() {
        let dir = Sandbox::new();
        let db = crate::database::open(&dir.0).unwrap();
        drop(db);
        let local = crate::database::backup(&dir.0).unwrap();
        let expected = fs::read(&local).unwrap();
        assert!(expected.starts_with(b"SQLite format 3\0"));
        let (config, requests, worker) = fixture(201, "", Duration::ZERO);
        let name = upload(&config, &dir.0, &local).unwrap();
        assert!(name.starts_with("bili-") && name.ends_with(local.file_name().unwrap().to_str().unwrap()));
        let (header, bytes) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(bytes, expected);
        let lower = header.to_ascii_lowercase();
        assert!(header.starts_with("PUT /%E7%9B%AE%E5%BD%95%20%E7%A9%BA%E6%A0%BC/%25/bili-"));
        assert!(lower.contains("if-none-match: *\r\n") && lower.contains("authorization: basic ") && !lower.contains("cookie:"));
        assert_eq!(fs::read(&local).unwrap(), expected);
        worker.join().unwrap();
        let invalid = dir.0.join("backups/data-1.db");
        fs::write(&invalid, b"not sqlite").unwrap();
        assert!(upload(&config, &dir.0, &invalid).unwrap_err().to_string().contains("校验"));
    }

    #[test]
    fn http_errors_redirect_and_timeout_are_explicit_and_never_expose_url_or_body() {
        for code in [401, 403, 404, 500, 302, 412] {
            let (config, requests, worker) = fixture(code, "secret-server-body", Duration::ZERO);
            let error = put(&config, "new.db", vec![0, 1, 255], Duration::from_secs(2)).unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains(&code.to_string()));
            for private in [&config.password, &config.directory, "secret-server-body", "leaked"] { assert!(!message.contains(private)); }
            requests.recv_timeout(Duration::from_secs(5)).unwrap();
            worker.join().unwrap();
        }
        let (config, requests, worker) = fixture(201, "", Duration::from_millis(200));
        let error = put(&config, "new.db", vec![0], Duration::from_millis(30)).unwrap_err();
        assert!(error.to_string().contains("超时"));
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn encrypted_config_roundtrip_missing_corrupt_and_failed_replace_preserve_original() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = Sandbox::new();
        assert!(load(&dir.0).unwrap().is_none());
        let legacy:Stored=serde_json::from_str(r#"{"config":{"directory":"https://example.test/","username":"u","password":"p","automatic":true},"last_success":"2026-12-16"}"#).unwrap();
        assert!(legacy.options_hash.is_none());assert_eq!(legacy.last_success.as_deref(),Some("2026-12-16"));assert!(legacy.config.automatic);
        let mut saved = Stored { config: Config { directory: "https://example.test/backups/".into(), username: "test-account".into(), password: "unique-password-credential".into(), automatic: true }, last_success: Some("2026-12-16".into()), options_hash:None };
        save(&dir.0, &saved).unwrap();
        let path = dir.0.join("webdav.dpapi");
        let ciphertext = fs::read(&path).unwrap();
        for private in [&saved.config.password, &saved.config.username, &saved.config.directory] { assert!(!ciphertext.windows(private.len()).any(|w| w == private.as_bytes())); }
        let loaded = load(&dir.0).unwrap().unwrap();
        assert_eq!(loaded.config, saved.config);
        assert_eq!(loaded.last_success, saved.last_success);
        let reloaded = loaded.last_success.as_deref().unwrap();
        assert_eq!(reloaded.parse::<jiff::civil::Date>().unwrap(), jiff::civil::date(2026, 12, 16));
        let lock = fs::File::options().read(true).share_mode(0).open(&path).unwrap();
        saved.config.password = "new-password".into();
        assert!(save(&dir.0, &saved).is_err());
        drop(lock);
        assert_eq!(fs::read(&path).unwrap(), ciphertext);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        fs::write(&path, b"broken dpapi").unwrap();
        assert!(load(&dir.0).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"broken dpapi");
        let config = crate::model::Config::default();
        crate::store::export_config(&config, &dir.0).unwrap();
        let export = fs::read_to_string(dir.0.join("export-config.json")).unwrap();
        assert!(!export.contains("webdav") && !export.contains("unique-password"));
    }
}
