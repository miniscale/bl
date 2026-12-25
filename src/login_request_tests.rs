use super::*;
use std::io::Write;

#[tokio::test]
async fn passport_requests_json_and_rejects_oversized_declared_body() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/poll?qrcode_key=fixture", listener.local_addr().unwrap());
    let client = Api::client_builder().no_proxy().build().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = crate::test_http::request(&stream).unwrap().to_ascii_lowercase();
        assert!(request.contains("\r\naccept: application/json\r\n"));
        assert!(!request.contains("\r\ncookie:"));
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 65537\r\nConnection: close\r\n\r\n").unwrap();
    });
    let error = passport(client.get(url)).await.unwrap_err();
    server.join().unwrap();
    assert_eq!(error.to_string(), "登录响应过大");
}
