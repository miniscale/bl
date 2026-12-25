//! 勋章页用独立线程加载视口附近的头像，开播通知在自己的运行时中读取同一份磁盘缓存。
//!
//! 两条路径均用不携带账号凭据的客户端，按主播 UID 协调下载和文件替换，复用不超过 128×128 的 PNG。
//! 滚动时撤销尚未领取的屏外请求。隐藏页面时停止整个勋章头像加载器，保留已写入的图片供下次使用。
//! 界面来源用 UID 加完整地址判旧，磁盘版本用原图路径摘要复用；两种身份规则分别服务迟到结果过滤与跨入口缓存。
use anyhow::{ensure, Context, Result};
use futures_util::{stream::FuturesUnordered, StreamExt};
use image::{ImageFormat, ImageReader};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, LazyLock, Mutex, Weak,
    },
    time::Duration,
};
use tokio::sync::{mpsc as queue, Notify};

const MAX_BYTES: usize = 2 * 1024 * 1024;
// 队列可暂存更多来源，但最多同时轮询四个加载任务；同一主播还会经过跨运行时的异步锁。
const MAX_IN_FLIGHT: usize = 4;
const CACHE_VERSION: &str = "v1";
// 仅声明当前构建的图片解码器支持的格式。
pub(crate) const IMAGE_ACCEPT: &str = "image/webp,image/png,image/jpeg,image/gif";

fn is_public_cdn_url(url: &url::Url) -> bool {
    url.username().is_empty() && url.password().is_none() && url.port().is_none()
        && url.host_str().is_some_and(|host| host == "hdslb.com" || host.ends_with(".hdslb.com"))
}

pub(crate) fn is_https_cdn_url(url: &url::Url) -> bool {
    url.scheme() == "https" && is_public_cdn_url(url)
}

/// 仅允许官方图片域及其子域，统一为 HTTPS，拒绝账号信息与非默认端口并去掉片段。
pub fn normalize_url(value: &str) -> Option<String> {
    // 在补协议和构造 URL 前限制输入长度，官方域名采用完整域或带点后缀匹配，避免相似恶意域名混入。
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
    if !matches!(url.scheme(), "http" | "https") || !is_public_cdn_url(&url) {
        return None;
    }
    url.set_scheme("https").ok()?;
    url.set_fragment(None);
    Some(url.into())
}

// 旧版勋章墙按完整地址的摘要命名。保留这套路径规则，便于首次访问时迁入按主播划分的目录。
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
    // 保持原宽高比例缩到边界内；动图经过静态解码后只输出单张 PNG，不把原始大图直接交给渲染器。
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

#[cfg(test)]
fn cached_file(directory: &Path, source: &str) -> Result<Option<PathBuf>> {
    validated_png(cache_path(directory, source))
}

fn validated_png(path: PathBuf) -> Result<Option<PathBuf>> {
    // 不存在与格式/尺寸不合格均视作未命中；实际文件读取错误仍向上传递，避免把权限问题伪装为可下载缺图。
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

// 公开图片和主播资料均使用不附加账号 Cookie、不跟随重定向的独立客户端。
fn public_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .pool_max_idle_per_host(2)
        .user_agent(concat!("BiliLotteryRust/", env!("CARGO_PKG_VERSION")))
        .build()
}

async fn get_limited(client: &reqwest::Client, source: &str, accept: &str, limit: usize, stop: &AtomicBool) -> Result<Vec<u8>> {
    ensure!(!stop.load(Ordering::Relaxed), "头像加载已停止");
    let mut response = client.get(source).header(reqwest::header::ACCEPT, accept).send().await?;
    ensure!(response.status().is_success(), "头像请求失败（HTTP {}）", response.status().as_u16());
    // 已声明长度的超大响应可以直接拒绝。没有长度或实际内容与声明不符时，逐块累计也能限制缓冲区大小。
    ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= limit as u64),
        "头像响应超过大小限制"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(!stop.load(Ordering::Relaxed), "头像加载已停止");
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= limit,
            "头像响应超过大小限制"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// 界面用主播 UID 和规范化地址共同去重。地址为空时仍能按 UID 找旧图，只有 UID 为零才表示没有对应主播。
#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
pub struct AvatarSource {
    anchor: u64,
    url: String,
}
impl AvatarSource {
    pub fn new(anchor: u64, url: &str) -> Self {
        Self { anchor, url: normalize_url(url).unwrap_or_default() }
    }
    pub fn is_empty(&self) -> bool { self.anchor == 0 }
    // 主播仍在墙上也可能换过头像。界面接收结果时核对完整来源，不能只比较 UID 或磁盘文件名。
    pub fn is_current(&self, sources: &HashMap<u64, Self>) -> bool {
        sources.get(&self.anchor) == Some(self)
    }
    fn version(&self) -> String {
        // 磁盘版本只取原图路径的摘要。不同接口返回的域名、查询参数和 @ 后的缩放规格都可能不同。
        // 查询参数或官方 CDN 域名变化会使界面来源更新，但同一原图仍可命中磁盘，省去重复下载。
        let url = url::Url::parse(&self.url).ok();
        let path = url.as_ref().map_or(self.url.as_str(), |u| u.path());
        let original = path.split_once('@').map_or(path, |(original, _)| original);
        format!("{:x}.png", md5::compute(original))
    }
}

// 登记表由两个运行时共用。先在短暂的同步锁内取得对应主播的异步锁，再释放表锁等待，其他主播仍可并行加载。
// 表中只保留弱引用，最后一个持有者和等待者离开后，该主播的锁就可以释放。
async fn lock_avatar(anchor: u64) -> tokio::sync::OwnedMutexGuard<()> {
    type Lock = tokio::sync::Mutex<()>;
    static LOCKS: LazyLock<Mutex<HashMap<u64, Weak<Lock>>>> = LazyLock::new(Default::default);
    let lock = {
        let mut locks = LOCKS.lock().unwrap();
        locks.retain(|_, lock| lock.strong_count() > 0);
        let slot = locks.entry(anchor).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(Lock::new(()));
            *slot = Arc::downgrade(&lock);
            lock
        })
    };
    lock.lock_owned().await
}

fn avatar_dir(directory: &Path, anchor: u64) -> PathBuf {
    directory.join(format!("uid-{anchor}"))
}

// 枚举与清理共用同一套命名规则，只接受迁移来的旧图和路径摘要命名的 PNG，保留目录中的其他文件。
fn avatar_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let files = match fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut paths = Vec::new();
    for entry in files {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".png")) else { continue; };
        if (id == "legacy" || id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())) && entry.file_type()?.is_file() {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

fn current_avatar(dir: &Path) -> Result<Option<PathBuf>> {
    // 只在来源未提供有效地址或通知只需任一已存头像时使用；目录枚举顺序不代表版本的新旧。
    for path in avatar_files(dir)? {
        if let Some(path) = validated_png(path)? { return Ok(Some(path)); }
    }
    Ok(None)
}

// 调用方持有该 UID 的锁。先核对目标版本，再尝试迁移旧图，最后才下载。新图就绪后才清理其他版本。
async fn fetch_locked(directory: &Path, source: &AvatarSource, client: &reqwest::Client, stop: &AtomicBool) -> Result<PathBuf> {
    let dir = avatar_dir(directory, source.anchor);
    let path = dir.join(source.version());
    if validated_png(path.clone())?.is_some() { return Ok(path); }
    let old = cache_path(directory, &source.url);
    let legacy = dir.join("legacy.png");
    if validated_png(old.clone())?.is_some() {
        fs::create_dir_all(&dir)?;
        fs::rename(old, &path)?;
    } else if validated_png(legacy.clone())?.is_some() {
        // 旧通知头像只记录了主播和房间号。首次取得有效地址时，把这张图归入该地址对应的版本。
        fs::rename(legacy, &path)?;
    } else {
        let bytes = get_limited(client, &source.url, IMAGE_ACCEPT, MAX_BYTES, stop).await?;
        let png = normalized_png(&bytes)?;
        fs::create_dir_all(&dir).context("创建头像缓存目录失败")?;
        crate::store::atomic_write(&path, &png)?;
    }
    for other in avatar_files(&dir)? {
        // 下载、解码、迁移或原子写入失败都会在清理前返回，保留旧图；单个旧版本删除失败则忽略，保留新图结果。
        if other != path { let _ = fs::remove_file(other); }
    }
    Ok(path)
}

async fn load_or_fetch(directory: &Path, source: &AvatarSource, client: &reqwest::Client, stop: &AtomicBool) -> Result<Option<PathBuf>> {
    // 锁覆盖命中复查、迁移、下载与清理，防止通知和勋章页同时替换同一个主播的版本。
    ensure!(source.anchor != 0, "缺少主播 UID");
    let _guard = lock_avatar(source.anchor).await;
    // 墙未提供有效地址时仅查本地。已有地址时按指定版本查找，不能把同一主播的另一版本当作当前图。
    if source.url.is_empty() { return current_avatar(&avatar_dir(directory, source.anchor)); }
    fetch_locked(directory, source, client, stop).await.map(Some)
}

fn anchor_profile(bytes: &[u8], anchor: u64) -> Result<(String, Option<String>)> {
    let response: serde_json::Value = serde_json::from_slice(bytes)?;
    let info = &response["data"]["info"];
    // 资料按房间查询，落盘却以主播为键。核对 UID 后才能使用返回的昵称和头像，地址无效时仍可保留昵称。
    ensure!(response["code"] == 0 && anchor != 0 && crate::api::num(&info["uid"]) == anchor, "主播资料不匹配");
    Ok((crate::api::text(&info["uname"]).trim().chars().take(200).collect(),
        normalize_url(crate::api::text(&info["face"]))))
}

// 在启动加载器之前迁移旧通知缓存，短号和长号均按 UID 合并，不碰其他文件。
pub fn migrate_live_avatars(dir: &Path) -> Result<()> {
    // 仅接受能按数字重新格式化回原名的普通文件，拒绝非规范命名；已有有效新目录缓存时只移除重复旧图。
    let files = match fs::read_dir(dir.join("live-avatars")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in files {
        let entry = entry?;
        let filename = entry.file_name();
        let Some((source, uid)) = filename.to_str().and_then(|s| s.strip_suffix(".png")).and_then(|s| s.split_once('-')) else { continue; };
        let (Ok(source), Ok(uid)) = (source.parse::<u64>(), uid.parse::<u64>()) else { continue; };
        if uid == 0 || filename != format!("{source}-{uid}.png").as_str() || !entry.file_type()?.is_file() { continue; }
        let target = avatar_dir(&dir.join("avatars"), uid);
        if current_avatar(&target)?.is_some() {
            fs::remove_file(entry.path())?;
        } else if validated_png(entry.path())?.is_some() {
            fs::create_dir_all(&target)?;
            fs::rename(entry.path(), target.join("legacy.png"))?;
        }
    }
    Ok(())
}

// 在同一 UID 锁内重新检查磁盘。先完成的勋章任务可同时省掉通知的资料和图片请求。
async fn live_avatar<F>(directory: &Path, anchor: u64, fetch: impl FnOnce() -> F) -> Option<PathBuf>
where
    F: std::future::Future<Output = Option<PathBuf>>,
{
    let _guard = lock_avatar(anchor).await;
    if let Some(path) = current_avatar(&avatar_dir(directory, anchor)).ok()? { return Some(path); }
    fetch().await
}

/// 开播通知给等待同一主播的锁、查询资料和下载图片合计三秒。命中缓存时直接返回图片路径，昵称留空。
/// 查询资料后即保存昵称，即使后续取图失败，调用方仍可使用已经取得的文字信息。
pub fn live_profile(dir: &Path, room: u64, anchor: u64) -> (String, Option<PathBuf>) {
    // 同步通知调用自建单线程运行时，三秒超时包住锁等待和整个取图流程；部分已核实的昵称可单独返回。
    let mut name = String::new();
    if anchor == 0 { return (name, None); }
    let directory = dir.join("avatars");
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return (name, None); };
    let avatar = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), live_avatar(&directory, anchor, || async {
            let client = public_client().ok()?;
            let stop = AtomicBool::new(false);
            let endpoint = format!("{}/live_user/v1/UserInfo/get_anchor_in_room?roomid={room}", crate::api::LIVE);
            let bytes = get_limited(&client, &endpoint, "application/json", 64 * 1024, &stop).await.ok()?;
            let (uname, face) = anchor_profile(&bytes, anchor).ok()?;
            name = uname;
            fetch_locked(&directory, &AvatarSource { anchor, url: face? }, &client, &stop).await.ok()
        })).await.ok().flatten()
    });
    runtime.shutdown_background();
    (name, avatar)
}

/// 结果携带主播 UID 和图片地址，界面可排除刷新之前的迟到结果。
pub struct LoadedAvatar {
    pub source: AvatarSource,
    pub result: Result<Option<PathBuf>, String>,
}

// 工作线程领取请求和界面撤销请求共用一个标记。先交换标记的一方生效，另一方看到已处理就放弃。
struct AvatarJob {
    // true 同时表示“工作器已领取”或“界面已撤销”，原子交换决定唯一胜者，不要求再区分这两种终态。
    source: AvatarSource,
    claimed: Arc<AtomicBool>,
}
impl AvatarJob {
    fn claim(self) -> Option<AvatarSource> {
        (!self.claimed.swap(true, Ordering::Relaxed)).then_some(self.source)
    }
}

/// 勋章页持有请求发送端和结果接收端。待领取项可随滚动撤销，已受理项跨帧去重，磁盘缓存跨加载器复用。
pub struct AvatarCache {
    sender: Option<queue::Sender<AvatarJob>>,
    queued: HashMap<AvatarSource, Arc<AtomicBool>>,
    receiver: mpsc::Receiver<LoadedAvatar>,
    // 跨帧去重包含排队、在途与已经成功/失败的来源；失败只在明确刷新时解除，不随每次绘制重试。
    requested: HashSet<AvatarSource>,
    failed: HashSet<AvatarSource>,
    stop: Arc<AtomicBool>,
    cancel: Arc<Notify>,
}
impl AvatarCache {
    pub fn start(ready: Arc<Notify>) -> Result<Self> {
        Self::in_directory(crate::store::dir().join("avatars"), ready)
    }
    fn in_directory(directory: PathBuf, ready: Arc<Notify>) -> Result<Self> {
        // 页面只尝试投递，队列满时交给后续重绘。工作线程完成文件处理后把路径或错误送回界面。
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
                            source: AvatarSource::default(),
                            result: Err(format!("创建头像运行时失败：{error}")),
                        });
                        return;
                    }
                };
                runtime.block_on(async move {
                    let client = match public_client() {
                        Ok(client) => client,
                        Err(error) => {
                            let _ = events.send(LoadedAvatar {
                                source: AvatarSource::default(),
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
                        &ready,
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
    /// 返回真表示已受理或已去重。未能入队时还要检查通道是否关闭，只有队列暂时已满才值得在重绘时重试。
    fn enqueue(&mut self, source: AvatarSource) -> bool {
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
    pub fn closed(&self) -> bool {
        self.sender.as_ref().is_none_or(queue::Sender::is_closed)
    }
    fn prune_queue(&mut self, wanted: impl Fn(&AvatarSource) -> bool) {
        // 取消不从有界通道中物理移除旧任务，工作器取出后由 claim 丢弃；释放容量可能要等下一帧。
        self.queued.retain(|source, claimed| {
            if wanted(source) { return !claimed.load(Ordering::Relaxed); }
            // 只有成功撤销时才解除去重。已被工作线程领取的图片继续加载，滚回这一行时可直接复用结果。
            if !claimed.swap(true, Ordering::Relaxed) { self.requested.remove(source); }
            false
        });
    }
    pub fn viewport(&mut self, sources: impl IntoIterator<Item = AvatarSource>) -> bool {
        // 返回 false 只说明本轮有来源未能入队；调用方再用 closed 区分暂时满队列与工作线程退出。
        // 仅在需要清理旧队列时构造查找集合。提交仍按传入的行顺序，避免哈希表遍历顺序让首行排到缓冲行之后。
        let ordered: Vec<_> = sources.into_iter().filter(|source| !source.is_empty()).collect();
        if !self.queued.is_empty() {
            let wanted: HashSet<_> = ordered.iter().collect();
            self.prune_queue(|source| wanted.contains(source));
        }
        // 遇到首个未能入队的来源就停止提交，下一帧会根据新的可见范围重新计算名单。
        ordered.into_iter().all(|source| self.enqueue(source))
    }
    pub fn drain(&mut self) -> Vec<LoadedAvatar> {
        // 这里只维护失败重试集合，返回项是否仍属于当前墙由面板按完整 AvatarSource 再次核对。
        let loaded: Vec<_> = self.receiver.try_iter().collect();
        for item in &loaded {
            // 缺图和加载错误都可在刷新后重试。来源若已从墙上移除，迟到的失败不能将它重新加入重试集合。
            if !matches!(&item.result, Ok(Some(_))) && self.requested.contains(&item.source) {
                self.failed.insert(item.source.clone());
            }
        }
        loaded
    }
    pub fn retry_failed(&mut self) -> Vec<LoadedAvatar> {
        let loaded = self.drain();
        // 进页或手动刷新时，连同刚刚收到的失败一起解除去重。实际请求仍等视口需要时才提交，成功和在途项不受影响。
        let failed = std::mem::take(&mut self.failed);
        self.requested.retain(|source| !failed.contains(source));
        loaded
    }
    /// 忘记墙刷新后消失的主播或旧图，其迟到结果由界面忽略。
    pub fn retain_sources(&mut self, sources: &HashMap<u64, AvatarSource>) {
        self.prune_queue(|source| source.is_current(sources));
        self.requested.retain(|source| source.is_current(sources));
        self.failed.retain(|source| source.is_current(sources));
    }
    pub fn stop(&mut self) {
        // 停止标记覆盖分块读取之间的检查，通知则唤醒可能还在等网络响应的任务循环。界面无需等待网络超时。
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
    ready: &Notify,
) {
    // 只在有并发空位时领取，后到的快请求可以先返回。取消时直接丢弃在途任务，单纯关闭队列则继续收完已领取的结果。
    // FuturesUnordered 按完成顺序交付；同一个慢 HTTP 或等待主播锁的任务不会阻塞其他已完成结果。
    let mut pending = FuturesUnordered::new();
    let mut closed = false;
    while !stop.load(Ordering::Relaxed) && (!closed || !pending.is_empty()) {
        tokio::select! {
            // 多个分支同时就绪时先响应取消，再交付已有结果，最后才领取新工作。
            biased;
            _ = cancel.notified() => break,
            Some(loaded) = pending.next(), if !pending.is_empty() => {
                if events.send(loaded).is_err() { break; }
                ready.notify_one();
            }
            job = jobs.recv(), if !closed && pending.len() < MAX_IN_FLIGHT => {
                let Some(job) = job else { closed = true; continue; };
                let Some(source) = job.claim() else { continue; };
                pending.push(async move {
                    let result = load_or_fetch(directory, &source, client, stop).await
                        .map_err(|error| format!("{error:#}"));
                    LoadedAvatar { source, result }
                });
            }
        }
    }
}

#[cfg(test)]
#[path = "medal_avatar_tests.rs"]
mod tests;
