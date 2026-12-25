use super::*;
use std::io::Write;

#[test]
fn redirect_requires_official_https_default_port_without_credentials() {
    let check = |raw: &str, previous| can_follow_image_redirect(&url::Url::parse(raw).unwrap(), previous);
    assert!(check("https://i1.hdslb.com/cover.png", 2));
    assert!(!check("https://i1.hdslb.com/cover.png", 3));
    for raw in ["http://i1.hdslb.com/cover.png", "https://i1.hdslb.com:8443/cover.png",
        "https://user@i1.hdslb.com/cover.png", "https://i1.hdslb.com.example/cover.png"] {
        assert!(!check(raw, 1), "{raw}");
    }
}

#[tokio::test]
async fn prize_headers_and_status_do_not_treat_a_stopped_redirect_as_success() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/cover.png", listener.local_addr().unwrap());
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3))
        .redirect(official_redirect_policy()).build().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = crate::test_http::request(&stream).unwrap().to_ascii_lowercase();
        assert!(request.contains("\r\naccept: image/webp,image/png,image/jpeg,image/gif\r\n"));
        assert!(!request.contains("\r\ncookie:"));
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:0/\r\nContent-Length: 2\r\nConnection: close\r\n\r\nxx").unwrap();
    });
    let error = download(&client, &url).await.unwrap_err();
    server.join().unwrap();
    assert_eq!(error.to_string(), "奖品图片请求失败（HTTP 302）");
}
