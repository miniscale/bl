//! 中奖通知奖品图片的官方 CDN 磁盘缓存。
//!
//! 图片下载仅在后台派发通知时执行，来源限制为 Bilibili 官方图片域，
//! 有界读取、解码为小尺寸 PNG 并原子落盘；相同地址后续直接命中缓存。
use crate::medal_avatar::{is_https_cdn_url, IMAGE_ACCEPT};
use anyhow::{ensure, Context, Result};
use image::{ImageFormat, ImageReader};
use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_CACHE_FILES: usize = 128;
const CACHE_VERSION: &str = "v1";
// Windows Toast 的 hero 区域按 16:9 横向裁切；统一把图片等比适配后居中放到透明画布，
// 避免方形红包图标或竖版奖品图被裁掉上下部分。按 2x 基准输出 728×360。
const HERO_WIDTH: u32 = 728;
const HERO_HEIGHT: u32 = 360;
const TEST_IMAGE_NAME: &str = "test-notification-image.png";
const DEFAULT_RED_IMAGE_NAME: &str = "default-red-envelope.png";
const DEFAULT_RED_IMAGE: &[u8] = include_bytes!("default-red-envelope.png");
static CACHE_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

fn cache_path(directory: &Path, source: &str) -> PathBuf {
    directory.join(format!("{CACHE_VERSION}-{:x}.png", md5::compute(source.as_bytes())))
}

fn official_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if can_follow_image_redirect(attempt.url(), attempt.previous().len()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

fn can_follow_image_redirect(url: &url::Url, previous: usize) -> bool {
    // reqwest 将当前请求也列入历史，首次跳转时 previous 为 1。
    previous < 3 && is_https_cdn_url(url)
}

fn valid_png(path: &Path) -> bool {
    let Ok(Some(bytes)) = crate::store::read_limited(path, MAX_BYTES) else { return false; };
    let Ok(mut reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format() else { return false; };
    if reader.format() != Some(ImageFormat::Png) { return false; }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(HERO_WIDTH);
    limits.max_image_height = Some(HERO_HEIGHT);
    limits.max_alloc = Some(8 * 1024 * 1024);
    reader.limits(limits);
    matches!(reader.decode(), Ok(image) if image.width() == HERO_WIDTH && image.height() == HERO_HEIGHT)
}

fn prune_cache(directory: &Path, current: &Path) {
    let Ok(entries) = fs::read_dir(directory) else { return; };
    let mut files = entries.filter_map(|entry| entry.ok()).filter_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        let digest = name.strip_prefix(&format!("{CACHE_VERSION}-"))?.strip_suffix(".png")?;
        if digest.len() != 32 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) || !entry.file_type().ok()?.is_file() {
            return None;
        }
        Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
    }).collect::<Vec<_>>();
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut excess = files.len().saturating_sub(MAX_CACHE_FILES);
    for (_, path) in files {
        if excess == 0 { break; }
        if path != current && fs::remove_file(path).is_ok() { excess -= 1; }
    }
}

fn normalized_png(bytes: &[u8]) -> Result<Vec<u8>> {
    ensure!(!bytes.is_empty() && bytes.len() <= MAX_BYTES, "奖品图片为空或超过大小限制");
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    ensure!(matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif)), "奖品图片格式不支持");
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let source = reader.decode()?;
    let fitted = source.resize(HERO_WIDTH, HERO_HEIGHT, image::imageops::FilterType::Lanczos3).to_rgba8();
    let mut canvas = image::RgbaImage::from_pixel(HERO_WIDTH, HERO_HEIGHT, image::Rgba([0, 0, 0, 0]));
    let x = i64::from((HERO_WIDTH - fitted.width()) / 2);
    let y = i64::from((HERO_HEIGHT - fitted.height()) / 2);
    image::imageops::overlay(&mut canvas, &fitted, x, y);
    let mut output = Cursor::new(Vec::new());
    canvas.write_to(&mut output, ImageFormat::Png)?;
    Ok(output.into_inner())
}

/// 生成或复用设置页「发送图片测试通知」使用的本地示例图。离线可用，不依赖网络。
pub fn test_image(directory: &Path) -> Result<PathBuf> {
    let target = directory.join(TEST_IMAGE_NAME);
    if valid_png(&target) { return Ok(target); }
    let bytes = test_png()?;
    fs::create_dir_all(directory).context("创建测试图片目录失败")?;
    crate::store::atomic_write(&target, &bytes)?;
    Ok(target)
}

/// Persist the bundled red-envelope cover for notifications whose API response
/// has no usable image (or whose remote image could not be downloaded).
pub fn default_red_image(directory: &Path) -> Option<PathBuf> {
    let target = directory.join(DEFAULT_RED_IMAGE_NAME);
    if valid_png(&target) {
        return Some(target);
    }
    let bytes = normalized_png(DEFAULT_RED_IMAGE).ok()?;
    fs::create_dir_all(directory).ok()?;
    crate::store::atomic_write(&target, &bytes).ok()?;
    Some(target)
}

// 模拟红包图标：红色圆角方块 + 白色圆形 + 闪电，居中放在透明 16:9 画布上。
fn test_png() -> Result<Vec<u8>> {
    let mut canvas = image::RgbaImage::from_pixel(HERO_WIDTH, HERO_HEIGHT, image::Rgba([0, 0, 0, 0]));
    let size = 232u32;
    let left = (HERO_WIDTH - size) / 2;
    let top = (HERO_HEIGHT - size) / 2;
    let red = image::Rgba([241, 65, 79, 255]);
    let white = image::Rgba([255, 255, 255, 255]);
    let (cx, cy) = (HERO_WIDTH as i32 / 2, HERO_HEIGHT as i32 / 2);
    for y in top..top + size {
        for x in left..left + size {
            if !rounded_inside(x, y, left, top, size, 44) { continue; }
            let dx = x as i32 - cx;
            let dy = y as i32 - cy;
            let pixel = if dx * dx + dy * dy <= 62 * 62 && !inside_bolt(dx, dy) { white } else { red };
            canvas.put_pixel(x, y, pixel);
        }
    }
    let mut output = Cursor::new(Vec::new());
    canvas.write_to(&mut output, ImageFormat::Png)?;
    Ok(output.into_inner())
}

fn rounded_inside(x: u32, y: u32, left: u32, top: u32, size: u32, radius: u32) -> bool {
    fn corner(pos: u32, size: u32, radius: u32) -> u32 {
        if pos < radius { radius - pos } else if pos >= size - radius { pos - (size - radius) + 1 } else { 0 }
    }
    let dx = corner(x - left, size, radius);
    let dy = corner(y - top, size, radius);
    dx * dx + dy * dy <= radius * radius
}

fn inside_bolt(dx: i32, dy: i32) -> bool {
    let points = [(20, -50), (-28, 6), (-2, 6), (-14, 50), (30, -8), (4, -8)];
    let mut inside = false;
    let mut j = points.len() - 1;
    for i in 0..points.len() {
        let (xi, yi) = points[i];
        let (xj, yj) = points[j];
        if (yi > dy) != (yj > dy) && dx < (xj - xi) * (dy - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

async fn fetch(directory: &Path, source: &str) -> Result<PathBuf> {
    let normalized = crate::medal_avatar::normalize_url(source).context("奖品图片地址不是官方 CDN 地址")?;
    let target = cache_path(directory, &normalized);
    if valid_png(&target) { return Ok(target); }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        // B 站 CDN 的部分图片会先跳到同一官方域名的 HTTPS 地址；只允许
        // 官方 HTTPS 域名内最多两次跳转；不把上一跳的地址和查询串放入 Referer。
        .redirect(official_redirect_policy())
        .referer(false)
        .retry(reqwest::retry::never())
        .pool_max_idle_per_host(1)
        .user_agent(concat!("BiliLotteryRust/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let bytes = download(&client, &normalized).await?;
    let png = normalized_png(&bytes)?;
    fs::create_dir_all(directory).context("创建奖品图片缓存目录失败")?;
    // Windows 上 rename 不能覆盖损坏的旧缓存；有效新图片已经下载并解码后才移除旧文件。
    if target.exists() { fs::remove_file(&target).context("清理损坏的奖品图片缓存失败")?; }
    crate::store::atomic_write(&target, &png)?;
    prune_cache(directory, &target);
    Ok(target)
}

async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let mut attempt = 1;
    let mut response = loop {
        match client.get(url).header(reqwest::header::ACCEPT, IMAGE_ACCEPT).send().await {
            Ok(result) => break result,
            // 仅重试连接/超时错误；收到 HTTP 响应（包括限流、未跟随的跳转）后不再尝试。
            Err(error) if attempt < 3 && (error.is_connect() || error.is_timeout()) => {
                tokio::time::sleep(Duration::from_millis(120 * attempt)).await;
                attempt += 1;
            }
            Err(error) => return Err(error.without_url().into()),
        }
    };
    ensure!(response.status().is_success(), "奖品图片请求失败（HTTP {}）", response.status().as_u16());
    ensure!(response.content_length().is_none_or(|size| size <= MAX_BYTES as u64), "奖品图片响应超过大小限制");
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(bytes.len().saturating_add(chunk.len()) <= MAX_BYTES, "奖品图片响应超过大小限制");
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn cached_image_async(directory: &Path, source: &str) -> Option<PathBuf> {
    cached_image_with_budget(directory, source, FETCH_BUDGET).await
}

/// 取图总预算：覆盖缓存锁等待、网络与解码。锁等待不再游离在超时之外，
/// 并发取图时调用方等待有界；超时只放弃本次取图，文字通知照常派发一次。
const FETCH_BUDGET: Duration = Duration::from_secs(6);

async fn cached_image_with_budget(directory: &Path, source: &str, budget: Duration) -> Option<PathBuf> {
    let normalized = crate::medal_avatar::normalize_url(source)?;
    // 超时丢弃整个 future：tokio 锁守卫随 drop 释放，不会长时间占用缓存锁。
    match tokio::time::timeout(budget, async {
        let _guard = CACHE_LOCK.lock().await;
        let target = cache_path(directory, &normalized);
        if valid_png(&target) { return Some(target); }
        fetch(directory, &normalized).await.ok()
    }).await {
        Ok(result) => result,
        Err(_) => None,
    }
}

/// 返回可交给系统通知的本地 PNG。下载失败不影响文字中奖通知。
///
/// 界面后台执行器不是 Tokio 运行时，直接在其中轮询 `tokio::time::timeout` 或
/// `reqwest` 会触发 panic 并终止进程。这里与开播头像查询一致，自建单线程运行时，
/// 在后台线程中同步等待结果。
pub fn cached_image(directory: &Path, source: &str) -> Option<PathBuf> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    let result = runtime.block_on(cached_image_async(directory, source));
    runtime.shutdown_background();
    result
}

#[cfg(test)]
#[path = "prize_image_request_tests.rs"]
mod request_tests;

#[cfg(test)]
mod tests {
    use super::*;

    // 生成一张符合 hero 画布规格的缓存夹具，模拟旧版下载后归一化落盘的文件。
    fn hero_fixture() -> Vec<u8> {
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2))
            .write_to(&mut encoded, ImageFormat::Png).unwrap();
        normalized_png(encoded.get_ref()).unwrap()
    }

    #[test]
    fn cache_key_is_stable_and_source_is_domain_checked() {
        let dir = Path::new("cache");
        assert_eq!(cache_path(dir, "https://i0.hdslb.com/a.png"), cache_path(dir, "https://i0.hdslb.com/a.png"));
        assert!(crate::medal_avatar::normalize_url("https://i0.hdslb.com/bfs/live/prize.png").is_some());
        assert!(crate::medal_avatar::normalize_url("https://evil.example/prize.png").is_none());
    }

    #[test]
    fn image_decode_is_bounded_and_outputs_png() {
        let mut image = image::RgbaImage::new(4, 3);
        image.put_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image).write_to(&mut encoded, ImageFormat::Png).unwrap();
        let result = normalized_png(encoded.get_ref()).unwrap();
        let mut reader = ImageReader::new(Cursor::new(&result)).with_guessed_format().unwrap();
        assert_eq!(reader.format(), Some(ImageFormat::Png));
        let decoded = reader.decode().unwrap();
        assert_eq!((decoded.width(), decoded.height()), (HERO_WIDTH, HERO_HEIGHT), "hero 画布必须固定 16:9 尺寸");
        let rgba = decoded.to_rgba8();
        assert_eq!(rgba.get_pixel(0, 0)[3], 0, "居中留白应为透明，避免 Toast 裁切原图");
        assert!(rgba.get_pixel(HERO_WIDTH / 2, HERO_HEIGHT / 2)[3] > 0, "原图内容应完整保留在画布中央");
        assert!(normalized_png(&vec![0; MAX_BYTES + 1]).is_err());
    }

    #[test]
    fn test_image_is_generated_reused_and_repaired() {
        let directory = std::env::temp_dir().join(format!("bili-prize-test-image-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let target = test_image(&directory).unwrap();
        assert!(valid_png(&target), "示例图必须是可交给 Toast 的 hero PNG");
        let first = fs::read(&target).unwrap();
        assert_eq!(test_image(&directory).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), first, "有效示例图应直接复用");
        fs::write(&target, b"broken").unwrap();
        assert!(!valid_png(&target));
        let repaired = test_image(&directory).unwrap();
        assert!(valid_png(&repaired), "损坏的示例图应重新生成");
        assert!(fs::read(&repaired).unwrap().len() > 100);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn default_red_image_is_persisted_and_repairs_corrupt_cache() {
        let directory = std::env::temp_dir().join(format!("bili-prize-default-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let target = default_red_image(&directory).expect("内置红包封面应可落盘");
        assert!(valid_png(&target));
        fs::write(&target, b"broken").unwrap();
        let repaired = default_red_image(&directory).expect("损坏封面应可修复");
        assert_eq!(repaired, target);
        assert!(valid_png(&repaired));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn cached_image_reuses_valid_file_without_network_and_rejects_corrupt_cache() {
        let directory = std::env::temp_dir().join(format!("bili-prize-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let source = "https://i0.hdslb.com/bfs/live/cache-hit.png";
        let normalized = crate::medal_avatar::normalize_url(source).unwrap();
        let target = cache_path(&directory, &normalized);

        fs::write(&target, hero_fixture()).unwrap();
        assert_eq!(cached_image(&directory, source).as_deref(), Some(target.as_path()));

        // 旧版 256px 方形缩略图不再视为可用 hero 图，避免 Toast 继续裁切。
        let mut square = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(250, 256))
            .write_to(&mut square, ImageFormat::Png).unwrap();
        fs::write(&target, square.get_ref()).unwrap();
        assert!(!valid_png(&target));
        fs::write(&target, [0, 1, 2, 3]).unwrap();
        assert!(!valid_png(&target));
        fs::write(&target, vec![0; MAX_BYTES + 1]).unwrap();
        assert!(!valid_png(&target));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn lock_wait_counts_toward_the_total_image_budget() {
        let directory = std::env::temp_dir().join(format!("bili-prize-lock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let source = "https://i0.hdslb.com/bfs/live/lock-budget.png";
        let normalized = crate::medal_avatar::normalize_url(source).unwrap();
        let target = cache_path(&directory, &normalized);
        fs::write(&target, hero_fixture()).unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let result = runtime.block_on(async {
            // 并发请求先持有缓存锁；等待方的总预算必须覆盖锁等待，准时降级为无图。
            let holder = tokio::spawn(async {
                let _guard = CACHE_LOCK.lock().await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            });
            tokio::time::sleep(Duration::from_millis(50)).await;
            let start = std::time::Instant::now();
            let result = cached_image_with_budget(&directory, source, Duration::from_millis(200)).await;
            assert!(result.is_none(), "锁等待超过预算应准时降级为无图");
            assert!(start.elapsed() < Duration::from_millis(450), "锁等待不应被计入预算之外");
            holder.await.unwrap();
            // 锁释放后预算内的缓存命中恢复正常，不因超时污染后续请求。
            cached_image_with_budget(&directory, source, FETCH_BUDGET).await
        });
        assert_eq!(result.as_deref(), Some(target.as_path()));
        runtime.shutdown_background();
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn cached_image_runs_on_plain_background_thread_without_tokio_runtime() {
        let directory = std::env::temp_dir().join(format!("bili-prize-thread-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let source = "https://i0.hdslb.com/bfs/live/thread-cache-hit.png";
        let normalized = crate::medal_avatar::normalize_url(source).unwrap();
        let target = cache_path(&directory, &normalized);
        fs::write(&target, hero_fixture()).unwrap();

        // 普通 std 线程没有 Tokio 运行时上下文，模拟 GPUI 后台执行器调用。
        let thread_dir = directory.clone();
        let result = std::thread::spawn(move || cached_image(&thread_dir, source))
            .join()
            .expect("后台线程不应因缺少 Tokio 运行时 panic");
        assert_eq!(result.as_deref(), Some(target.as_path()));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    #[ignore = "需要 Windows 图形环境，单独运行 --ignored --nocapture"]
    fn cached_image_runs_on_gpui_background_executor() {
        let directory = std::env::temp_dir().join(format!("bili-prize-gpui-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let source = "https://i0.hdslb.com/bfs/live/gpui-executor-cache-hit.png";
        let normalized = crate::medal_avatar::normalize_url(source).unwrap();
        let target = cache_path(&directory, &normalized);
        fs::write(&target, hero_fixture()).unwrap();

        let cleanup = directory.clone();
        gpui_kit::application().run(move |cx| {
            gpui_kit::init(cx);
            // 复现界面通知取图路径：在 GPUI 后台执行器上运行，非 Tokio 运行时。
            let task = cx.background_executor().spawn(async move { cached_image(&directory, source) });
            cx.spawn(async move |cx| {
                let result = task.await;
                assert_eq!(result.as_deref(), Some(target.as_path()));
                cx.update(|cx| cx.quit());
            }).detach();
        });
        let _ = fs::remove_dir_all(cleanup);
    }

    #[test]
    fn cache_pruning_keeps_the_current_image_and_caps_old_files() {
        let directory = std::env::temp_dir().join(format!("bili-prize-prune-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let current = directory.join(format!("{CACHE_VERSION}-{:032x}.png", 500));
        for index in 0..MAX_CACHE_FILES {
            let path = directory.join(format!("{CACHE_VERSION}-{:032x}.png", index));
            fs::write(&path, b"cache").unwrap();
        }
        fs::write(&current, b"new image").unwrap();
        prune_cache(&directory, &current);
        assert!(current.is_file());
        let count = fs::read_dir(&directory).unwrap().count();
        assert_eq!(count, MAX_CACHE_FILES);
        fs::remove_dir_all(directory).unwrap();
    }
}
