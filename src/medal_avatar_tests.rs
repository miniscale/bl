//! 用临时目录和本地回环服务验证勋章墙与开播通知如何共享头像，覆盖地址校验、旧缓存迁移和版本替换。
//! 队列测试手动控制工作项的领取次序，网络测试则保留未响应的连接，验证并发上限与页面隐藏时的取消行为。
//! 回环下载用例直接构造内部来源绕过生产域名准入，地址安全性由规范化测试单独覆盖；全部图片落在独享临时目录。
use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::atomic::AtomicUsize,
};

// 目录名包含进程号与纳秒时间戳，缓存迁移和删除只操作本用例创建的文件，避免污染真实头像缓存。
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

// 使用大于缓存规格的非方形原图，便于区分可作为下载输入的图片和可直接交给界面打开的缓存文件。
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
    // 对照协议补齐、HTTP 升级和片段移除，再覆盖相似域、账号信息、端口、本地协议与脚本协议的拒绝边界。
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
fn live_profile_only_accepts_the_expected_anchor_and_official_face() {
    // 主播不匹配时整份资料作废。仅头像地址不符合要求时，通知仍能显示已核实的昵称。
    let bytes = br#"{"code":0,"data":{"info":{"uid":"7","uname":" Alice ","face":"//i1.hdslb.com/bfs/face/a.jpg"}}}"#;
    assert_eq!(anchor_profile(bytes, 7).unwrap(), ("Alice".into(), Some("https://i1.hdslb.com/bfs/face/a.jpg".into())));
    assert!(anchor_profile(bytes, 8).is_err());
    assert!(anchor_profile(br#"{"code":-1,"data":{"info":{"uid":7}}}"#, 7).is_err());
    let invalid = br#"{"code":0,"data":{"info":{"uid":7,"uname":"Alice","face":"https://example.org/a.jpg"}}}"#;
    assert_eq!(anchor_profile(invalid, 7).unwrap(), ("Alice".into(), None));
}

#[test]
fn legacy_live_avatars_merge_room_aliases_and_keep_other_files() {
    let directory = TestDirectory::new();
    let dir = &directory.0;
    migrate_live_avatars(dir).unwrap();
    let old = dir.join("live-avatars");
    fs::create_dir(&old).unwrap();
    // 同一主播的长短房间号应合并，不同主播即使复用同一房间号仍要分开存放。重复执行迁移不应再改变结果。
    for (room, uid) in [(12, 7), (22966160, 7), (12, 8)] {
        fs::write(old.join(format!("{room}-{uid}.png")), preview_png(uid)).unwrap();
    }
    let unrelated = old.join("other.png");
    fs::write(&unrelated, b"untouched").unwrap();
    migrate_live_avatars(dir).unwrap();
    migrate_live_avatars(dir).unwrap();
    assert_eq!(fs::read_dir(&old).unwrap().count(), 1);
    assert_eq!(fs::read(unrelated).unwrap(), b"untouched");
    for uid in [7, 8] {
        let paths = avatar_files(&avatar_dir(&dir.join("avatars"), uid)).unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(fs::read(&paths[0]).unwrap(), preview_png(uid));
    }
}

#[test]
fn avatar_cache_reuses_disk_across_loaders_without_second_request() {
    // 只开一个连接的服务同时检验无账号 Cookie、同主播锁去重及跨加载器复用，第二次命中不能依赖存活网络。
    let directory = TestDirectory::new();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let source = AvatarSource { anchor: 807, url: format!("http://{}/avatar", server.local_addr().unwrap()) };
    let avatars = directory.0.join("avatars");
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
        // 显式恢复阻塞读取，让不同系统对监听套接字模式的继承差异不影响逐字节读取请求头。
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
        let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
        assert!(!request.contains("\r\ncookie:"));
        assert!(request.contains(&format!("\r\naccept: {IMAGE_ACCEPT}\r\n")));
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
        let alias = AvatarSource { anchor: 807, url: format!("{}@64w.jpg?ts=3", source.url) };
        // 按列出的顺序首次轮询，让墙先取得主播锁。缩放地址和通知应复用同一文件，通知甚至无需再查询资料。
        let (first, other, notice) = tokio::join!(biased;
            load_or_fetch(&avatars, &source, &client, &stop),
            load_or_fetch(&avatars, &alias, &client, &stop),
            live_avatar(&avatars, 807, || async { panic!("notice requested profile while wall was downloading") }),
        );
        assert_eq!(first.as_ref().unwrap(), other.as_ref().unwrap());
        assert_eq!(first.as_ref().unwrap(), &notice);
        first.unwrap().unwrap()
    });
    thread.join().unwrap();
    let second = runtime.block_on(async {
        let fresh_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        // 服务已经退出，改用新客户端并只给出主播 UID，验证没有地址时仍能从磁盘找到之前生成的头像。
        load_or_fetch(&avatars, &AvatarSource::new(807, ""), &fresh_client, &stop).await.unwrap().unwrap()
    });
    assert_eq!(first, second);
    assert_eq!(avatar_files(&avatar_dir(&avatars, 807)).unwrap(), [first.clone()]);
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    let dimensions = image::image_dimensions(&first).unwrap();
    assert!(dimensions.0 <= 128 && dimensions.1 <= 128);
}

#[tokio::test]
async fn notice_first_reuses_legacy_wall_image_and_replaces_only_changed_version() {
    // 反过来让通知先拿锁，并将停止标记置位禁止补发网络；域名和缩放不同仍应迁移到同一原图版本。
    let directory = TestDirectory::new();
    let dir = &directory.0;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let stop = AtomicBool::new(true); // 缓存未命中时禁止发出任何请求。
    let notice = AvatarSource::new(809, "//i1.hdslb.com/bfs/face/a.jpg");
    let wall = AvatarSource::new(809, "//i0.hdslb.com/bfs/face/a.jpg@96w.webp?ts=2");
    let original = cache_path(dir, &notice.url);
    fs::write(&original, preview_png(1)).unwrap();
    // 这次通知先持锁并主动让出执行机会，墙随后排队。二者地址不同但原图相同，应共享迁移后的同一文件。
    let (hit, loaded) = tokio::join!(biased;
        live_avatar(dir, 809, || async {
            tokio::task::yield_now().await;
            fetch_locked(dir, &notice, &client, &stop).await.ok()
        }),
        load_or_fetch(dir, &wall, &client, &stop),
    );
    let path = hit.unwrap();
    assert_eq!(loaded.unwrap().as_ref(), Some(&path));
    assert!(!original.exists());
    // 新版本第一次获取失败时旧图必须可用。补齐新版本的旧式缓存后再次加载，才允许清理先前的图片。
    let changed = AvatarSource::new(809, "//i0.hdslb.com/bfs/face/b.jpg");
    assert!(load_or_fetch(dir, &changed, &client, &stop).await.is_err());
    assert_eq!(fs::read(&path).unwrap(), preview_png(1));
    fs::write(cache_path(dir, &changed.url), preview_png(2)).unwrap();
    let updated = load_or_fetch(dir, &changed, &client, &stop).await.unwrap().unwrap();
    assert!(!path.exists());
    assert_eq!(fs::read(&updated).unwrap(), preview_png(2));
    assert_eq!(avatar_files(&avatar_dir(dir, 809)).unwrap(), [updated]);
    assert!(load_or_fetch(dir, &AvatarSource::new(810, ""), &client, &stop).await.unwrap().is_none());
}

#[test]
fn corrupt_or_oversized_cached_images_are_not_treated_as_hits() {
    // 分别验证字节上限、格式、真实文件尺寸和静态 PNG 要求；能解码的原图也不能绕过缓存规格检查。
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

// 将队列接收端和结果发送端交给测试，精确安排滚动、领取和回报的次序，无需启动真实加载线程。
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
    let wall: Vec<_> = (1..=500).map(|i| AvatarSource::new(i, &format!("https://i0.hdslb.com/{i}.png"))).collect();
    let mut downloaded = HashSet::new();
    // 工作线程尚未领取首屏任务就滚到底部。队列里仍有首屏项，但已失去领取资格，滚回时才按新视口补入。
    assert!(cache.viewport(wall[..44].iter().cloned()));
    assert!(cache.viewport(wall[480..].iter().cloned()));
    for (range, total) in [(480..500, 20), (480..500, 20), (0..20, 40), (10..30, 50), (480..500, 50)] {
        assert!(cache.viewport(wall[range.clone()].iter().cloned()));
        while let Ok(job) = jobs.try_recv() {
            if let Some(source) = job.claim() {
                assert!(wall[range.clone()].contains(&source));
                assert!(downloaded.insert(source.clone()));
                events.send(LoadedAvatar {source, result: Ok(Some("cached.png".into()))}).unwrap();
            }
        }
        cache.drain();
        assert_eq!(downloaded.len(), total);
    }
}

#[test]
fn failed_avatars_retry_only_after_explicit_refresh_and_successes_stay_deduplicated() {
    // 等价规范化地址只领取一次；失败在普通重绘时保持去重，显式刷新才解除，已成功来源始终无需重排。
    let (mut cache, mut jobs, events) = mock_cache(8);
    let source = AvatarSource::new(14, "https://i0.hdslb.com/bfs/face/retry.jpg");
    let alias = AvatarSource::new(14, "//i0.hdslb.com/bfs/face/retry.jpg");
    cache.viewport([alias.clone(), source.clone()]);
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), source);
    assert!(jobs.try_recv().is_err());
    events
        .send(LoadedAvatar {
            source: source.clone(),
            result: Err("temporary timeout".into()),
        })
        .unwrap();
    assert_eq!(cache.drain().len(), 1);
    cache.viewport([alias.clone()]);
    assert!(jobs.try_recv().is_err());
    cache.retry_failed();
    cache.viewport([alias.clone(), source.clone()]);
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), source);
    assert!(jobs.try_recv().is_err());
    events
        .send(LoadedAvatar {
            source: source.clone(),
            result: Ok(Some(PathBuf::from("cached.png"))),
        })
        .unwrap();
    assert_eq!(cache.drain().len(), 1);
    cache.retry_failed();
    cache.viewport([alias, source]);
    assert!(jobs.try_recv().is_err());
    // 模拟结果刚到、面板尚未收取就刷新。刷新应先收结果再解除失败项的去重，避免用户必须再点一次。
    let pending = AvatarSource::new(15, "https://i0.hdslb.com/bfs/face/pending.jpg");
    cache.viewport([pending.clone()]);
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), pending);
    events
        .send(LoadedAvatar {
            source: pending.clone(),
            result: Err("just arrived".into()),
        })
        .unwrap();
    assert_eq!(cache.retry_failed().len(), 1);
    cache.viewport([pending.clone()]);
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), pending);
}

#[test]
fn refreshed_wall_releases_stale_urls_without_requeueing_current_avatars() {
    // 刷新先遗忘旧地址及其失败记录，再注入迟到失败，验证它不会把已经移除的来源复活为待重试项。
    let (mut cache, mut jobs, events) = mock_cache(8);
    let current = AvatarSource::new(17, "https://i0.hdslb.com/current.png");
    let stale = AvatarSource::new(18, "https://i0.hdslb.com/stale.png");
    assert!(cache.viewport([current.clone(), stale.clone()]));
    let sources = [jobs.try_recv().unwrap(), jobs.try_recv().unwrap()].map(|job| job.claim().unwrap());
    assert_eq!(HashSet::from(sources), HashSet::from([current.clone(), stale.clone()]));
    events.send(LoadedAvatar { source: stale.clone(), result: Err("timeout".into()) }).unwrap();
    cache.drain();
    cache.retain_sources(&HashMap::from([(17, current.clone())]));
    assert_eq!(cache.requested, HashSet::from([current]));
    assert!(cache.failed.is_empty());
    // 旧地址已经从当前墙移除，迟到的错误不能恢复它的失败标记。将来再次出现这个地址时应允许正常入队。
    events.send(LoadedAvatar { source: stale.clone(), result: Err("late timeout".into()) }).unwrap();
    cache.drain();
    assert!(cache.failed.is_empty(), "removed pending sources must stay forgotten");
    assert!(cache.viewport([AvatarSource::new(17, "//i0.hdslb.com/current.png")]));
    assert!(jobs.try_recv().is_err());
    assert!(cache.viewport([stale.clone()]));
    assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), stale);
}

#[test]
fn replaced_avatar_and_closed_worker_are_not_treated_as_current_or_busy() {
    // 同一个 UID 换图后旧任务已撤销，但它仍占着唯一的队列位置。新图暂时无法入队，与接收端退出是两种状态。
    let (mut cache, jobs, _) = mock_cache(1);
    let original = AvatarSource::new(8, "//i0.hdslb.com/old.png");
    let fresh = AvatarSource::new(8, "//i0.hdslb.com/new.png");
    let sources = HashMap::from([(8, fresh.clone())]);
    assert!(cache.viewport([original.clone()]));
    assert!(!original.is_current(&sources));
    assert!(fresh.is_current(&sources));
    cache.retain_sources(&sources);
    assert!(cache.requested.is_empty());
    assert!(!cache.viewport([fresh]));
    assert!(!cache.closed());
    drop(jobs);
    assert!(cache.closed());
}

#[test]
fn viewport_queues_the_first_rows_before_buffered_rows() {
    // 故意只留两个位置，核对部分入队时优先保留列表前两行，并通知界面稍后重试其余行。
    let (mut cache, mut jobs, _) = mock_cache(2);
    let rows: Vec<_> = (1..=5).map(|n| AvatarSource::new(n, &format!("https://i0.hdslb.com/{n}.png"))).collect();
    assert!(!cache.viewport(rows.clone()));
    for row in &rows[..2] {
        assert_eq!(jobs.try_recv().unwrap().claim().unwrap(), *row);
    }
}

#[tokio::test]
async fn slow_avatars_do_not_block_other_results_or_exceed_the_limit() {
    // 提交并发上限加一项，服务端挂住前四个连接，再只回复最后一个；以真实交付和第五个连接验证完成顺序。
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let directory = TestDirectory::new();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (sender, mut jobs) = queue::channel(MAX_IN_FLIGHT + 1);
    let (events, receiver) = mpsc::channel();
    for n in 0..=MAX_IN_FLIGHT {
        let source = AvatarSource { anchor: n as u64 + 100, url: format!("http://{}/{n}", server.local_addr().unwrap()) };
        sender.try_send(AvatarJob { source, claimed: Default::default() }).unwrap();
    }
    let stop = AtomicBool::new(false);
    let (cancel, ready) = (Notify::new(), Notify::new());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let worker = run_jobs(&directory.0, &mut jobs, &events, &client, &stop, &cancel, &ready);
    let serve = async {
        let mut sockets = Vec::new();
        for _ in 0..MAX_IN_FLIGHT {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            sockets.push(stream);
        }
        // 多提交一个任务，先让所有并发位置都等待响应，验证多出的任务仍留在可撤销的队列里。
        assert_eq!(sender.capacity(), MAX_IN_FLIGHT, "one extra job must remain queued");
        let body = png();
        // 只回复最后一个连接。前面的慢请求仍挂起时，界面应收到这张图，工作器也应立即领取排队的下一项。
        let last = sockets.last_mut().unwrap();
        last.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await.unwrap();
        last.write_all(&body).await.unwrap();
        ready.notified().await;
        assert!(receiver.try_recv().unwrap().result.unwrap().unwrap().is_file());
        let _extra = server.accept().await.unwrap();
        cancel.notify_one();
        sockets
    };
    tokio::time::timeout(Duration::from_secs(4), async { tokio::join!(worker, serve) })
        .await.expect("a slow response blocked the viewport");
    assert!(receiver.try_recv().is_err());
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
        let source = AvatarSource { anchor: 888, url: format!("http://{}/stalled-avatar", server.local_addr().unwrap()) };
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
        let ready = Notify::new();
        let worker = run_jobs(&directory.0, &mut jobs, &events, &client, &stop, &cancel, &ready);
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
            // 只发响应头，不发正文。把连接作为返回值保留到工作器退出，排除服务端提前断开导致读取结束的情况。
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
