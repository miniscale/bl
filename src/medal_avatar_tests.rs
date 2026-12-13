//! 使用临时目录和本地回环服务测试头像缓存，不请求真实 CDN。
//! 覆盖 URL 限制、磁盘复用、输出尺寸校验、失败重试去重及隐藏时取消正文读取。
use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::atomic::AtomicUsize,
};

struct TestDirectory(PathBuf);
impl TestDirectory {
    fn new() -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("bili-avatar-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn png() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(240, 180, image::Rgba([50, 140, 220, 255]));
    let mut output = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut output, ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

#[test]
fn avatar_sources_only_allow_public_bilibili_image_hosts() {
    assert_eq!(
        normalize_url("//i0.hdslb.com/bfs/face/a.jpg#old").unwrap(),
        "https://i0.hdslb.com/bfs/face/a.jpg"
    );
    assert_eq!(
        normalize_url("http://i2.hdslb.com/bfs/face/a.jpg").unwrap(),
        "https://i2.hdslb.com/bfs/face/a.jpg"
    );
    for source in [
        "file:///C:/private.png",
        "https://127.0.0.1/a",
        "https://i0.hdslb.com.evil.test/a",
        "https://user@i0.hdslb.com/a",
        "https://i0.hdslb.com:123/a",
        "javascript:alert(1)",
        "",
    ] {
        assert!(normalize_url(source).is_none(), "{source}");
    }
}

#[test]
fn avatar_cache_reuses_disk_across_loaders_without_second_request() {
    let directory = TestDirectory::new();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let source = format!("http://{}/avatar", server.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let observed = requests.clone();
    let body = png();
    let thread = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let mut stream = loop {
            match server.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && started.elapsed() < Duration::from_secs(4) =>
                {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(error) => panic!("avatar test accept: {error}"),
            }
        };
        // Windows 上接受的连接会继承监听套接字的非阻塞模式。
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = vec![];
        let mut byte = [0];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        assert!(!String::from_utf8_lossy(&request)
            .to_lowercase()
            .contains("cookie:"));
        observed.fetch_add(1, Ordering::Relaxed);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(&body).unwrap();
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let stop = AtomicBool::new(false);
    let first = runtime.block_on(async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        load_or_fetch(&directory.0, &source, &client, &stop)
            .await
            .unwrap()
    });
    thread.join().unwrap();
    let second = runtime.block_on(async {
        let fresh_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        // 监听服务已经退出，此时仍成功才证明跨加载器复用了磁盘缓存。
        load_or_fetch(&directory.0, &source, &fresh_client, &stop)
            .await
            .unwrap()
    });
    assert_eq!(first, second);
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    let dimensions = image::image_dimensions(&first).unwrap();
    assert!(dimensions.0 <= 128 && dimensions.1 <= 128);
}

#[test]
fn corrupt_or_oversized_cached_images_are_not_treated_as_hits() {
    let directory = TestDirectory::new();
    let source = "https://i0.hdslb.com/avatar.jpg";
    let path = cache_path(&directory.0, source);
    fs::write(&path, b"not an image").unwrap();
    assert!(cached_file(&directory.0, source).unwrap().is_none());
    assert!(normalized_png(&vec![0; MAX_BYTES + 1]).is_err());
    assert!(normalized_png(b"<svg></svg>").is_err());
    // 原图可解码也不能直接当缓存：GPUI 直接打开文件，必须限制文件本身的图片尺寸。
    fs::write(&path, png()).unwrap();
    assert!(cached_file(&directory.0, source).unwrap().is_none());
    let mut gif = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(64, 64)
        .write_to(&mut gif, ImageFormat::Gif)
        .unwrap();
    fs::write(&path, gif.into_inner()).unwrap();
    assert!(cached_file(&directory.0, source).unwrap().is_none());
    fs::write(&path, normalized_png(&png()).unwrap()).unwrap();
    assert_eq!(cached_file(&directory.0, source).unwrap(), Some(path));
    assert_ne!(
        cache_path(&directory.0, source),
        cache_path(&directory.0, "https://i0.hdslb.com/new.jpg")
    );
}

fn mock_cache(capacity: usize) -> (AvatarCache, queue::Receiver<AvatarJob>, mpsc::Sender<LoadedAvatar>) {
    let (sender, jobs) = queue::channel(capacity);
    let (events, receiver) = mpsc::channel();
    let cache = AvatarCache {
        sender: Some(sender),
        queued: HashMap::new(),
        receiver,
        requested: HashSet::new(),
        failed: HashSet::new(),
        stop: Arc::new(AtomicBool::new(false)),
        cancel: Arc::new(Notify::new()),
    };
    (cache, jobs, events)
}

#[test]
fn viewport_skips_superseded_jobs_and_reuses_loaded_sources_after_scrolling() {
    let (mut cache, mut jobs, events) = mock_cache(64);
    let wall: Vec<_> = (0..500).map(|i| format!("https://i0.hdslb.com/{i}.png")).collect();
    let mut downloaded = HashSet::new();
    assert!(cache.viewport(wall[..44].iter().cloned()));
    assert!(cache.viewport(wall[480..].iter().cloned()));
    for (range, total) in [(480..500, 20), (480..500, 20), (0..20, 40), (10..30, 50), (480..500, 50)] {
        assert!(cache.viewport(wall[range.clone()].iter().cloned()));
        while let Ok(job) = jobs.try_recv() {
            if let Some(source) = job.claim() {
                assert!(wall[range.clone()].contains(&source));
                assert!(downloaded.insert(source.clone()));
                events.send(LoadedAvatar {source, result: Ok("cached.png".into())}).unwrap();
            }
        }
        cache.drain();
        assert_eq!(downloaded.len(), total);
    }
}

#[test]
fn failed_avatars_retry_only_after_explicit_refresh_and_successes_stay_deduplicated() {
    let (mut cache, mut jobs, events) = mock_cache(8);
    let source = "https://i0.hdslb.com/bfs/face/retry.jpg";
    let alias = "//i0.hdslb.com/bfs/face/retry.jpg";
    cache.viewport([alias.into(), source.into()]);
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), source);
    assert!(jobs.try_recv().is_err());
    events
        .send(LoadedAvatar {
            source: source.into(),
            result: Err("temporary timeout".into()),
        })
        .unwrap();
    assert_eq!(cache.drain().len(), 1);
    cache.viewport([alias.into()]);
    assert!(jobs.try_recv().is_err());
    cache.retry_failed();
    cache.viewport([alias.into(), source.into()]);
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), source);
    assert!(jobs.try_recv().is_err());
    events
        .send(LoadedAvatar {
            source: source.into(),
            result: Ok(PathBuf::from("cached.png")),
        })
        .unwrap();
    assert_eq!(cache.drain().len(), 1);
    cache.retry_failed();
    cache.viewport([alias.into(), source.into()]);
    assert!(jobs.try_recv().is_err());
    let pending = "https://i0.hdslb.com/bfs/face/pending.jpg";
    cache.viewport([pending.into()]);
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), pending);
    events
        .send(LoadedAvatar {
            source: pending.into(),
            result: Err("just arrived".into()),
        })
        .unwrap();
    assert_eq!(cache.retry_failed().len(), 1);
    cache.viewport([pending.into()]);
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), pending);
}

#[test]
fn refreshed_wall_releases_stale_urls_without_requeueing_current_avatars() {
    let (mut cache, mut jobs, events) = mock_cache(8);
    let current = "https://i0.hdslb.com/current.png";
    let stale = "https://i0.hdslb.com/stale.png";
    assert!(cache.viewport([current.into(), stale.into()]));
    let sources = [jobs.try_recv().unwrap(), jobs.try_recv().unwrap()].map(|job| job.claim().unwrap());
    assert_eq!(HashSet::from(sources), HashSet::from([current.into(), stale.into()]));
    events.send(LoadedAvatar { source: stale.into(), result: Err("timeout".into()) }).unwrap();
    cache.drain();
    cache.retain_sources(&[current.to_string()].into_iter().collect());
    assert_eq!(cache.requested, [current.to_string()].into_iter().collect());
    assert!(cache.failed.is_empty());
    events.send(LoadedAvatar { source: stale.into(), result: Err("late timeout".into()) }).unwrap();
    cache.drain();
    assert!(cache.failed.is_empty(), "removed pending sources must stay forgotten");
    assert!(cache.viewport(["//i0.hdslb.com/current.png".into()]));
    assert!(jobs.try_recv().is_err());
    assert!(cache.viewport([stale.into()]));
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), stale);
}

#[test]
fn hiding_cancels_a_stalled_avatar_response_without_waiting_for_http_timeout() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let directory = TestDirectory::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source = format!("http://{}/stalled-avatar", server.local_addr().unwrap());
        let (sender, mut jobs) = queue::channel(8);
        let (events, receiver) = mpsc::channel();
        sender.send(AvatarJob { source, claimed: Arc::new(AtomicBool::new(false)) }).await.unwrap();
        let stop = AtomicBool::new(false);
        let cancel = Notify::new();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let worker = run_jobs(&directory.0, &mut jobs, &events, &client, &stop, &cancel);
        let hide = async {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\n\r\n")
                .await
                .unwrap();
            // 保持套接字和未完成正文存活，直到工作器因隐藏取消而退出。
            stop.store(true, Ordering::Relaxed);
            cancel.notify_one();
            stream
        };
        tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(worker, hide) })
            .await
            .expect("hidden avatar worker must cancel before the ten-second HTTP timeout");
        assert!(receiver.try_recv().is_err());
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 0);
    });
}
