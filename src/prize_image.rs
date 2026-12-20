//! 中奖通知奖品图片的官方 CDN 磁盘缓存。
//!
//! 图片下载仅在后台派发通知时执行，来源限制为 Bilibili 官方图片域，
//! 有界读取、解码为小尺寸 PNG 并原子落盘；相同地址后续直接命中缓存。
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
static CACHE_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

fn cache_path(directory: &Path, source: &str) -> PathBuf {
    directory.join(format!("{CACHE_VERSION}-{:x}.png", md5::compute(source.as_bytes())))
}

fn valid_png(path: &Path) -> bool {
    let Ok(Some(bytes)) = crate::store::read_limited(path, MAX_BYTES) else { return false; };
    let Ok(mut reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format() else { return false; };
    if reader.format() != Some(ImageFormat::Png) { return false; }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(256);
    limits.max_image_height = Some(256);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().is_ok()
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
    let mut output = Cursor::new(Vec::new());
    reader.decode()?.thumbnail(256, 256).write_to(&mut output, ImageFormat::Png)?;
    Ok(output.into_inner())
}

async fn fetch(directory: &Path, source: &str) -> Result<PathBuf> {
    let normalized = crate::medal_avatar::normalize_url(source).context("奖品图片地址不是官方 CDN 地址")?;
    let target = cache_path(directory, &normalized);
    if valid_png(&target) { return Ok(target); }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .pool_max_idle_per_host(1)
        .user_agent("BiliLotteryRust/0.6 prize-image-cache")
        .build()?;
    let mut response = client.get(&normalized).send().await?.error_for_status()?;
    ensure!(response.content_length().is_none_or(|size| size <= MAX_BYTES as u64), "奖品图片响应超过大小限制");
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(bytes.len().saturating_add(chunk.len()) <= MAX_BYTES, "奖品图片响应超过大小限制");
        bytes.extend_from_slice(&chunk);
    }
    let png = normalized_png(&bytes)?;
    fs::create_dir_all(directory).context("创建奖品图片缓存目录失败")?;
    // Windows 上 rename 不能覆盖损坏的旧缓存；有效新图片已经下载并解码后才移除旧文件。
    if target.exists() { fs::remove_file(&target).context("清理损坏的奖品图片缓存失败")?; }
    crate::store::atomic_write(&target, &png)?;
    prune_cache(directory, &target);
    Ok(target)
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
mod tests {
    use super::*;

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
        assert_eq!(ImageReader::new(Cursor::new(result)).with_guessed_format().unwrap().format(), Some(ImageFormat::Png));
        assert!(normalized_png(&vec![0; MAX_BYTES + 1]).is_err());
    }

    #[test]
    fn cached_image_reuses_valid_file_without_network_and_rejects_corrupt_cache() {
        let directory = std::env::temp_dir().join(format!("bili-prize-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let source = "https://i0.hdslb.com/bfs/live/cache-hit.png";
        let normalized = crate::medal_avatar::normalize_url(source).unwrap();
        let target = cache_path(&directory, &normalized);

        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2))
            .write_to(&mut encoded, ImageFormat::Png).unwrap();
        fs::write(&target, encoded.get_ref()).unwrap();
        assert_eq!(cached_image(&directory, source).as_deref(), Some(target.as_path()));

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
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2))
            .write_to(&mut encoded, ImageFormat::Png).unwrap();
        fs::write(&target, encoded.get_ref()).unwrap();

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
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2))
            .write_to(&mut encoded, ImageFormat::Png).unwrap();
        fs::write(&target, encoded.get_ref()).unwrap();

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
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2))
            .write_to(&mut encoded, ImageFormat::Png).unwrap();
        fs::write(&target, encoded.get_ref()).unwrap();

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
