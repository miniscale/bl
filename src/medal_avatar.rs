//! 使用不携带账号凭据的独立工作线程加载公开 CDN 头像。
//!
//! 按规范 URL 去重，图片转成不超过 128×128 的 PNG 后持久缓存，后续启动可复用。
//! 失败仅在显式刷新后重新入队；隐藏界面时取消在途读取，避免等待完整网络超时。
use anyhow::{ensure, Context, Result};
use image::{ImageFormat, ImageReader};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
use tokio::sync::{mpsc as queue, Notify};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const CACHE_VERSION: &str = "v1";

/// 仅允许官方图片域及其子域，统一为 HTTPS，拒绝账号信息与非默认端口并去掉片段。
pub fn normalize_url(value: &str) -> Option<String> {
    if value.len() > 2048 {
        return None;
    }
    let value = value.trim();
    let value = if value.starts_with("//") {
        format!("https:{value}")
    } else {
        value.to_string()
    };
    let mut url = url::Url::parse(&value).ok()?;
    let host = url.host_str()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !(host == "hdslb.com" || host.ends_with(".hdslb.com"))
    {
        return None;
    }
    url.set_scheme("https").ok()?;
    url.set_fragment(None);
    Some(url.into())
}

// 摘要仅用作稳定文件名，不是安全校验；版本前缀便于将来切换缓存格式。
fn cache_path(directory: &Path, source: &str) -> PathBuf {
    directory.join(format!(
        "{CACHE_VERSION}-{:x}.png",
        md5::compute(source.as_bytes())
    ))
}

/// 输入字节、解码尺寸和分配量分别受限，最终只输出小尺寸的静态 PNG。
fn normalized_png(bytes: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_BYTES,
        "头像文件过大或为空"
    );
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    ensure!(
        matches!(
            reader.format(),
            Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif)
        ),
        "头像图片格式不支持"
    );
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().context("头像图片无法解码")?;
    let mut output = Cursor::new(Vec::new());
    decoded
        .thumbnail(128, 128)
        .write_to(&mut output, ImageFormat::Png)?;
    Ok(output.into_inner())
}

/// 生成离线示例头像，用于验证图片渲染，无需请求网络。
pub fn preview_png(seed: u64) -> Vec<u8> {
    let colors = [
        [92, 151, 191],
        [174, 130, 174],
        [103, 158, 141],
        [205, 156, 107],
        [121, 142, 191],
        [185, 139, 150],
    ];
    let background = colors[(seed % colors.len() as u64) as usize];
    let mut portrait = image::RgbaImage::from_pixel(
        128,
        128,
        image::Rgba([background[0], background[1], background[2], 255]),
    );
    for (x, y, pixel) in portrait.enumerate_pixels_mut() {
        let dx = x as i32 - 64;
        let dy = y as i32 - 54;
        if dx * dx + dy * dy <= 30 * 30 {
            *pixel = image::Rgba([249, 225, 196, 255]);
        }
        if dx * dx + (y as i32 - 133).pow(2) <= 52 * 52 {
            *pixel = image::Rgba([242, 244, 249, 255]);
        }
        if dx * dx + dy * dy <= 31 * 31 && y < 41 {
            *pixel = image::Rgba([61, 65, 80, 255]);
        }
        if ((x as i32 - 53).pow(2) + (y as i32 - 56).pow(2) < 7)
            || ((x as i32 - 75).pow(2) + (y as i32 - 56).pow(2) < 7)
        {
            *pixel = image::Rgba([61, 65, 80, 255]);
        }
    }
    let mut output = Cursor::new(Vec::new());
    portrait
        .write_to(&mut output, ImageFormat::Png)
        .expect("encode built-in sample avatar");
    output.into_inner()
}

fn cached_file(directory: &Path, source: &str) -> Result<Option<PathBuf>> {
    let path = cache_path(directory, source);
    let meta = match fs::metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BYTES as u64 {
        return Ok(None);
    }
    // 渲染器直接打开缓存文件，不能只验证一个被丢弃的内存缩略图。
    // 缓存本身必须是可解码且不超过 128×128 的 PNG，命中时无需再次编码。
    let Some(bytes) = crate::store::read_limited(&path, MAX_BYTES)? else { return Ok(None); };
    let mut reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    if reader.format() != Some(ImageFormat::Png) {
        return Ok(None);
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(128);
    limits.max_image_height = Some(128);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    if reader.decode().is_err() {
        return Ok(None);
    }
    Ok(Some(path))
}

async fn load_or_fetch(
    directory: &Path,
    source: &str,
    client: &reqwest::Client,
    stop: &AtomicBool,
) -> Result<PathBuf> {
    if let Some(path) = cached_file(directory, source)? {
        return Ok(path);
    }
    ensure!(!stop.load(Ordering::Relaxed), "头像加载已停止");
    let mut response = client.get(source).send().await?.error_for_status()?;
    ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= MAX_BYTES as u64),
        "头像文件超过2MiB"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(!stop.load(Ordering::Relaxed), "头像加载已停止");
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= MAX_BYTES,
            "头像文件超过2MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    let png = normalized_png(&bytes)?;
    fs::create_dir_all(directory).context("创建头像缓存目录失败")?;
    let path = cache_path(directory, source);
    let temp = directory.join(format!(
        "{CACHE_VERSION}-{:x}-{}.tmp",
        md5::compute(source.as_bytes()),
        std::process::id()
    ));
    fs::write(&temp, png).context("写入头像缓存失败")?;
    if let Err(error) = fs::rename(&temp, &path) {
        // 另一个窗口可能已完成相同缓存；只有确认目标文件有效后才容忍替换失败。
        let _ = fs::remove_file(&temp);
        if cached_file(directory, source)?.is_none() {
            return Err(error).context("保存头像缓存失败");
        }
    }
    Ok(path)
}

/// 工作线程结果携带规范源 URL；界面用它排除刷新前已被移除的旧头像结果。
pub struct LoadedAvatar {
    pub source: String,
    pub result: Result<PathBuf, String>,
}

// 工作线程和视口更新只有一方能领取排队项。已开始的请求仍可完成并复用。
struct AvatarJob {
    source: String,
    claimed: Arc<AtomicBool>,
}
impl AvatarJob {
    fn claim(self) -> Option<String> {
        (!self.claimed.swap(true, Ordering::Relaxed)).then_some(self.source)
    }
}

/// 有界请求队列及会话内去重状态；磁盘缓存独立于此对象的生命周期。
pub struct AvatarCache {
    sender: Option<queue::Sender<AvatarJob>>,
    queued: HashMap<String, Arc<AtomicBool>>,
    receiver: mpsc::Receiver<LoadedAvatar>,
    requested: HashSet<String>,
    failed: HashSet<String>,
    stop: Arc<AtomicBool>,
    cancel: Arc<Notify>,
}
impl AvatarCache {
    pub fn start() -> Result<Self> {
        Self::in_directory(crate::store::dir().join("avatars"))
    }
    fn in_directory(directory: PathBuf) -> Result<Self> {
        let (sender, mut jobs) = queue::channel(64);
        let (events, receiver) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let cancel = Arc::new(Notify::new());
        let worker_cancel = cancel.clone();
        std::thread::Builder::new()
            .name("bili-medal-avatars".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = events.send(LoadedAvatar {
                            source: String::new(),
                            result: Err(format!("创建头像运行时失败：{error}")),
                        });
                        return;
                    }
                };
                runtime.block_on(async move {
                    // 公开图片请求不附加账号 Cookie，也不继承业务 API 的连接池。
                    let client = reqwest::Client::builder()
                        .timeout(Duration::from_secs(10))
                        .connect_timeout(Duration::from_secs(5))
                        .redirect(reqwest::redirect::Policy::none())
                        .retry(reqwest::retry::never())
                        .pool_max_idle_per_host(2)
                        .user_agent("BiliLotteryRust/0.1 avatar-cache")
                        .build();
                    let client = match client {
                        Ok(client) => client,
                        Err(error) => {
                            let _ = events.send(LoadedAvatar {
                                source: String::new(),
                                result: Err(format!("创建头像请求器失败：{error}")),
                            });
                            return;
                        }
                    };
                    run_jobs(
                        &directory,
                        &mut jobs,
                        &events,
                        &client,
                        &worker_stop,
                        &worker_cancel,
                    )
                    .await;
                });
                runtime.shutdown_timeout(Duration::from_secs(1));
            })
            .context("创建头像缓存线程失败")?;
        Ok(Self {
            sender: Some(sender),
            queued: HashMap::new(),
            receiver,
            requested: HashSet::new(),
            failed: HashSet::new(),
            stop,
            cancel,
        })
    }
    /// true 表示已受理或已去重；false 表示本次未能入队，应在可见刷新时重试。
    /// 入队失败也可能是发送端已经关闭，不能一概解释成队列已满。
    fn enqueue(&mut self, source: String) -> bool {
        if self.requested.contains(&source) {
            return true;
        }
        let claimed = Arc::new(AtomicBool::new(false));
        let job = AvatarJob { source: source.clone(), claimed: claimed.clone() };
        if self
            .sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(job).is_ok())
        {
            self.queued.insert(source.clone(), claimed);
            self.requested.insert(source);
            return true;
        }
        false
    }
    fn prune_queue(&mut self, wanted: &HashSet<String>) {
        self.queued.retain(|source, claimed| {
            if wanted.contains(source) { return !claimed.load(Ordering::Relaxed); }
            if !claimed.swap(true, Ordering::Relaxed) { self.requested.remove(source); }
            false
        });
    }
    pub fn viewport(&mut self, sources: impl IntoIterator<Item = String>) -> bool {
        let wanted = sources.into_iter().filter_map(|url| normalize_url(&url)).collect();
        self.prune_queue(&wanted);
        wanted.into_iter().all(|source| self.enqueue(source))
    }
    pub fn drain(&mut self) -> Vec<LoadedAvatar> {
        let loaded: Vec<_> = self.receiver.try_iter().collect();
        for item in &loaded {
            if item.result.is_err() && self.requested.contains(&item.source) {
                self.failed.insert(item.source.clone());
            }
        }
        loaded
    }
    pub fn retry_failed(&mut self) -> Vec<LoadedAvatar> {
        let loaded = self.drain();
        // 显式刷新才移除失败项的去重标记，成功及在途项保持去重，避免每次界面刷新都重试。
        let failed = std::mem::take(&mut self.failed);
        self.requested.retain(|source| !failed.contains(source));
        loaded
    }
    /// 忘记墙刷新后消失的 URL，其迟到结果由界面忽略；仍在墙中的成功和在途项继续去重。
    pub fn retain_sources(&mut self, sources: &HashSet<String>) {
        self.prune_queue(sources);
        self.requested.retain(|source| sources.contains(source));
        self.failed.retain(|source| sources.contains(source));
    }
    pub fn stop(&mut self) {
        // Notify 可立即打断等待请求或正文的 Future；停止标记也覆盖分块读取间隙。
        self.stop.store(true, Ordering::Relaxed);
        self.cancel.notify_one();
        self.sender.take();
    }
}
impl Drop for AvatarCache {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn run_jobs(
    directory: &Path,
    jobs: &mut queue::Receiver<AvatarJob>,
    events: &mpsc::Sender<LoadedAvatar>,
    client: &reqwest::Client,
    stop: &AtomicBool,
    cancel: &Notify,
) {
    // 串行消费下载，取消信号优先于新任务及响应完成；无需为隐藏页面排空旧队列。
    loop {
        let job = tokio::select! {
            biased;
            _ = cancel.notified() => break,
            source = jobs.recv() => match source { Some(source) => source, None => break },
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Some(source) = job.claim() else { continue; };
        let result = tokio::select! {
            biased;
            _ = cancel.notified() => break,
            result = load_or_fetch(directory, &source, client, stop) => result.map_err(|error| format!("{error:#}")),
        };
        if events.send(LoadedAvatar { source, result }).is_err() {
            break;
        }
    }
}

#[cfg(test)]
#[path = "medal_avatar_tests.rs"]
mod tests;
