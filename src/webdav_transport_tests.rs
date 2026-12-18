use super::*;
use std::{io::{BufRead, BufReader, Read, Write}, net::TcpListener, process::Command, thread, time::{Duration, Instant}};

#[test]
fn endpoint_transport_policy_matrix_accepts_only_https_and_literal_loopback_http() {
    for directory in [
        "https://example.test/webdav/",
        "https://127.0.0.1/webdav/",
        "http://127.0.0.1/webdav/",
        "http://127.0.0.2/webdav/",
        "http://[::1]/webdav/",
    ] {
        let config = Config { directory: directory.into(), ..Default::default() };
        assert!(config.endpoint().is_ok(), "must allow {directory}");
    }

    for directory in [
        "http://localhost/webdav/",
        "http://example.localhost/webdav/",
        "http://127.0.0.1.example.test/webdav/",
        "http://127.0.0.1.nip.io/webdav/",
        "http://10.0.0.1/webdav/",
        "http://192.168.1.4/webdav/",
        "http://0.0.0.0/webdav/",
        "http://[::]/webdav/",
        "http://[::ffff:127.0.0.1]/webdav/",
    ] {
        let config = Config { directory: directory.into(), ..Default::default() };
        assert!(config.parse_endpoint().is_ok(), "legacy structure should remain readable: {directory}");
        assert!(config.endpoint().is_err(), "must reject network use of {directory}");
        assert!(remote_url(&config, "probe.db").is_err(), "must reject URL construction for {directory}");
        assert!(client(&config, Duration::from_secs(1)).is_err(), "must reject client construction for {directory}");
    }
}

#[test]
fn legacy_encrypted_http_config_loads_without_rewriting_and_cannot_be_saved() {
    let dir = tests::Sandbox::new();
    let path = dir.0.join("webdav.dpapi");
    let legacy = Stored {
        config: Config { directory: "http://legacy.example.test/backups/".into(), username: "legacy-user".into(), password: "legacy-password".into(), automatic: true },
        last_success: Some("2026-12-16".into()),
        options_hash: Some("legacy-hash".into()),
    };
    let ciphertext = crate::store::crypt(&serde_json::to_vec(&legacy).unwrap(), true).unwrap();
    std::fs::write(&path, &ciphertext).unwrap();

    let loaded = load(&dir.0).unwrap().unwrap();
    assert_eq!(loaded.config, legacy.config);
    assert_eq!(loaded.last_success, legacy.last_success);
    assert_eq!(loaded.options_hash, legacy.options_hash);
    assert_eq!(std::fs::read(&path).unwrap(), ciphertext, "loading must preserve original encrypted bytes");
    assert!(save(&dir.0, &loaded).is_err(), "legacy HTTP must be explicitly migrated before save");
    assert_eq!(std::fs::read(&path).unwrap(), ciphertext, "rejected save must preserve original encrypted bytes");

    let migrated = Stored {
        config: Config { directory: "https://legacy.example.test/backups/".into(), ..loaded.config.clone() },
        ..loaded
    };
    save(&dir.0, &migrated).unwrap();
    let restored = load(&dir.0).unwrap().unwrap();
    assert_eq!(restored.config, migrated.config);
    assert_eq!(restored.last_success, migrated.last_success);
    assert_eq!(restored.options_hash, migrated.options_hash);
}

#[test]
fn unreadable_encrypted_config_is_never_rewritten_or_replaced() {
    let dir = tests::Sandbox::new();
    let path = dir.0.join("webdav.dpapi");
    let damaged = b"damaged DPAPI test fixture";
    std::fs::write(&path, damaged).unwrap();

    assert!(load(&dir.0).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), damaged);
}

#[test]
fn loopback_http_bypasses_process_proxy_in_isolated_child() {
    if let Ok(address) = std::env::var("WEBDAV_PROXY_TEST_CHILD") {
        let config = Config { directory: format!("http://{address}/"), ..Default::default() };
        put(&config, "probe.db", b"proxy-bypass".to_vec(), Duration::from_secs(5)).unwrap();
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("webdav::transport_tests::loopback_http_bypasses_process_proxy_in_isolated_child")
        .arg("--nocapture")
        .env("WEBDAV_PROXY_TEST_CHILD", address.to_string())
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("http_proxy", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("all_proxy", "http://127.0.0.1:9")
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    listener.set_nonblocking(true).unwrap();
    let (mut socket, _) = loop {
        match listener.accept() {
            Ok(accepted) => break accepted,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("child did not connect directly to loopback: {error}"),
        }
    };
    // Windows 的 accept 会继承监听套接字的非阻塞模式；后续按阻塞方式读取完整请求。
    socket.set_nonblocking(false).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut input = BufReader::new(socket.try_clone().unwrap());
    let mut header = String::new();
    loop {
        let mut line = String::new();
        assert!(input.read_line(&mut line).unwrap() > 0, "child request ended before headers");
        let end = line == "\r\n";
        header.push_str(&line);
        if end { break; }
    }
    let content_length = header.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
    }).unwrap_or(0);
    let mut body = vec![0; content_length];
    input.read_exact(&mut body).unwrap();
    assert!(header.starts_with("PUT /probe.db HTTP/1.1"));
    assert_eq!(body, b"proxy-bypass");
    write!(socket, "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();

    let status = child.wait().unwrap();
    assert!(status.success(), "isolated child failed with {status}");
}
