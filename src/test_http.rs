//! 单请求回环测试共用的 HTTP 读取器。长连接测试单独保留跨请求缓冲区。
//! 仅处理测试客户端发出的定长 UTF-8 请求，返回包含请求行、头部和正文的完整文本。
use std::io::{self, BufRead, BufReader, Read};

// 每次新建缓冲器仅适用于单请求连接；不处理分块传输，也不将预取的后续请求交回调用方。
pub fn request(stream: impl Read) -> io::Result<String> {
    const MAX_HEADER: usize = 65_536;
    let mut input = BufReader::new(stream);
    let mut bytes = Vec::new();
    // 上限覆盖请求行和结束空行。每次只允许再读剩余额度，避免没有换行的输入无限增长。
    loop {
        let len = bytes.len();
        let read = input.by_ref().take((MAX_HEADER - len) as u64).read_until(b'\n', &mut bytes)?;
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "incomplete or oversized header"));
        }
        if &bytes[len..] == b"\r\n" { break; }
    }
    // 未声明长度时按无正文处理。沿用同一个缓冲读取器，避免丢掉读头部时预取的正文。
    let size = String::from_utf8_lossy(&bytes).lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>())
    }).transpose().map_err(io::Error::other)?.unwrap_or(0);
    let header = bytes.len();
    // 正文按 Content-Length 精确读取；测试辅助器仅限制头部大小，正文分配失败会返回错误。
    bytes.try_reserve(size).map_err(io::Error::other)?;
    bytes.resize(header + size, 0);
    input.read_exact(&mut bytes[header..])?;
    String::from_utf8(bytes).map_err(io::Error::other)
}

// 串接两个读取源模拟头和正文分批到达，并分别检查正文截断和头部未结束。
#[test]
fn short_connection_handles_fragmented_and_truncated_bodies() {
    let head = "POST / HTTP/1.1\r\ncontent-LENGTH: 3\r\n\r\n";
    assert_eq!(request(head.as_bytes().chain(&b"abc"[..])).unwrap(), format!("{head}abc"));
    assert_eq!(request(head.as_bytes()).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    assert!(request(&b"GET / HTTP/1.1\r\n"[..]).is_err());
}
