//! 直播弹幕二进制协议的有界编解码。
//!
//! 只保留认证、心跳回复和抽奖相关事件。聊天消息只解析命令名，不保留完整消息树。
//! 包数量、递归深度、累计解压量与输出事件数各自设限，避免嵌套压缩放大资源占用。
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::io::Read;
// 原始单批和每层输入最多 4 MiB，嵌套各层展开的字节还要累计扣减同一个预算。
const MAX: usize = 4 * 1024 * 1024;

/// 按大端顺序写入 16 字节包头：总长度、头长度、协议版本、操作码和序号。
pub fn encode(op: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 16);
    out.extend_from_slice(&((body.len() + 16) as u32).to_be_bytes());
    out.extend_from_slice(&16u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&op.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// 解码一次收到的字节批次；所有嵌套压缩包共享解压预算和包计数。
/// 任一子包解析失败就丢弃整批结果，调用方不会收到错误位置之前的部分事件。
pub fn decode(bytes: &[u8]) -> Result<Vec<(u32, Value)>> {
    let mut out = Vec::new();
    let mut budget = MAX;
    let mut packets = 0;
    parse(bytes, 0, &mut budget, &mut packets, &mut out)?;
    Ok(out)
}
// 非业务弹幕只取命令名，未出现 cmd 按空串处理；无效 JSON 仍使本批失败，不静默吞掉协议损坏。
#[derive(Deserialize)]
struct Command { #[serde(default, deserialize_with = "is_lottery")] cmd: bool }
// 直接匹配借用的命令名，普通聊天无需分配 String。非字符串仍须消费完整值，不能吞掉解析错误。
fn is_lottery<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<bool, D::Error> {
    use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
    struct Match;
    impl<'de> Visitor<'de> for Match {
        type Value = bool;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str("JSON command") }
        fn visit_str<E>(self, s: &str) -> Result<bool, E> {
            Ok(s.contains("ANCHOR_LOT") || s.contains("RED_POCKET"))
        }
        fn visit_unit<E>(self) -> Result<bool, E> { Ok(false) }
        fn visit_bool<E>(self, _: bool) -> Result<bool, E> { Ok(false) }
        fn visit_i64<E>(self, _: i64) -> Result<bool, E> { Ok(false) }
        fn visit_u64<E>(self, _: u64) -> Result<bool, E> { Ok(false) }
        fn visit_f64<E>(self, _: f64) -> Result<bool, E> { Ok(false) }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(false)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(false)
        }
    }
    deserializer.deserialize_any(Match)
}
fn parse(bytes: &[u8], depth: usize, budget: &mut usize, packets: &mut usize, out: &mut Vec<(u32, Value)>) -> Result<()> {
    // 深度从零开始；每层先验证尺寸，随后只在完整且合法的包头范围内切片。
    ensure!(depth <= 4 && bytes.len() <= MAX, "数据包超过限制");
    let mut pos = 0;
    while pos < bytes.len() {
        *packets += 1;
        ensure!(*packets <= 4096, "消息数量超过限制");
        ensure!(bytes.len() - pos >= 16, "数据包头不完整");
        let b = &bytes[pos..];
        let size = u32::from_be_bytes(b[0..4].try_into()?) as usize;
        let header = u16::from_be_bytes(b[4..6].try_into()?);
        let ver = u16::from_be_bytes(b[6..8].try_into()?);
        let op = u32::from_be_bytes(b[8..12].try_into()?);
        // 固定字段只占前 16 字节。按声明的头长跳过扩展字段，总长则决定下一包的起点。
        ensure!(header >= 16 && size >= header as usize && size <= b.len(), "数据包长度非法");
        let data = &b[header as usize..size];
        if ver == 2 || ver == 3 {
            // 版本 2 使用 zlib，版本 3 使用 Brotli；解压后仍可能包含多个协议包。
            let reader: Box<dyn Read + '_> = if ver == 2 {
                Box::new(flate2::read::ZlibDecoder::new(data))
            } else { Box::new(brotli::Decompressor::new(data, 4096)) };
            let mut inflated = Vec::new();
            // 多读一个字节用于判定超限，不能让解码器无界构建解压结果。
            reader.take((*budget + 1) as u64).read_to_end(&mut inflated)?;
            ensure!(inflated.len() <= *budget, "解压总量超过限制");
            // 外层展开出的内层压缩包本身已计入预算，递归再扣其展开量，不能借嵌套重新获得 4 MiB 额度。
            *budget -= inflated.len();
            parse(&inflated, depth + 1, budget, packets, out)?;
        } else if ver > 3 { bail!("未知协议版本"); }
        else if op == 3 || op == 8 { push_event(op, data, out)?; }
        else if op == 5 {
            // 先只反序列化命令名，命中抽奖或红包后才为整条消息构建 JSON 树。
            let command: Command = serde_json::from_slice(data)?;
            if command.cmd {
                push_event(op, data, out)?;
            }
        }
        pos += size;
    }
    Ok(())
}
fn push_event(op: u32, data: &[u8], out: &mut Vec<(u32, Value)>) -> Result<()> {
    // 认证、心跳回复与抽奖事件共享本批输出上限。
    ensure!(data.len() <= 64 * 1024, "单条弹幕事件超过64KiB限制");
    ensure!(out.len() < 64, "单批弹幕事件过多");
    // 心跳回复是二进制人气值，收到即可确认存活，无需按 JSON 解析。
    let value = if op == 3 { Value::Null } else { serde_json::from_slice(data)? };
    out.push((op, value));
    Ok(())
}
// 以本地构造的数据包验证长度、压缩、聊天丢弃及认证/业务事件的共享上限。
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn roundtrip() { let b = encode(5, br#"{"cmd":"ANCHOR_LOT_START"}"#); assert_eq!(decode(&b).unwrap()[0].1["cmd"], "ANCHOR_LOT_START"); }
    #[test] fn discard_chat() { assert!(decode(&encode(5, br#"{"cmd":"DANMU_MSG","info":[1,2]}"#)).unwrap().is_empty()); }
    #[test] fn discard_non_string_command_without_failing_batch() {
        for body in [br#"{"cmd":7}"#.as_slice(), br#"{"cmd":null}"#, br#"{}"#] {
            assert!(decode(&encode(5, body)).unwrap().is_empty());
        }
        let mut batch = encode(5, br#"{"cmd":{"nested":[1]}}"#);
        batch.extend(encode(5, br#"{"cmd":["RED_POCKET"]}"#));
        batch.extend(encode(5, br#"{"cmd":"RED\u005fPOCKET"}"#));
        assert_eq!(decode(&batch).unwrap().len(), 1);
        assert!(decode(&encode(5, br#"{"cmd":}"#)).is_err());
    }
    #[test] fn malformed() { let mut b = encode(5, b"{}"); b[3] = 255; assert!(decode(&b).is_err()); assert!(decode(&[0; 5]).is_err()); }
    // 心跳也占输出名额，这批数据会先触发事件数限制，不能单独验证协议包计数上限。
    #[test] fn packet_limit() { let b = encode(3, &[]).repeat(4097); assert!(decode(&b).is_err()); }
    #[test] fn binary_heartbeat_replies_share_the_event_limit() {
        let ack = encode(3, &42u32.to_be_bytes());
        assert_eq!(decode(&ack).unwrap(), vec![(3, Value::Null)]);
        let mut mixed = ack.repeat(63);
        mixed.extend(encode(8, br#"{"code":0}"#));
        assert_eq!(decode(&mixed).unwrap().len(), 64);
        mixed.extend(ack);
        assert!(decode(&mixed).is_err());
    }
    #[test] fn authentication_responses_share_event_limits() {
        let auth = encode(8, br#"{"code":0}"#);
        assert_eq!(decode(&auth.repeat(64)).unwrap().len(), 64);
        assert!(decode(&auth.repeat(65)).is_err());
        let oversized = serde_json::json!({"code":0,"message":"a".repeat(64 * 1024)}).to_string();
        assert!(decode(&encode(8, oversized.as_bytes())).is_err());
    }
    // 两种排列都超过同一批 64 项上限，防止认证或业务事件在某一顺序下绕过累计限制。
    #[test] fn mixed_authentication_and_lottery_responses_share_event_limit() {
        let mut packets = encode(8, br#"{"code":0}"#).repeat(64);
        packets.extend(encode(5, br#"{"cmd":"ANCHOR_LOT_START"}"#));
        assert!(decode(&packets).is_err());
        let mut packets = encode(5, br#"{"cmd":"ANCHOR_LOT_START"}"#).repeat(64);
        packets.extend(encode(8, br#"{"code":0}"#));
        assert!(decode(&packets).is_err());
    }
    #[test] fn compressed() {
        use std::io::Write;
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&encode(5, br#"{"cmd":"ANCHOR_LOT_START"}"#)).unwrap();
        let mut packet = encode(5, &z.finish().unwrap()); packet[7] = 2;
        assert_eq!(decode(&packet).unwrap()[0].1["cmd"], "ANCHOR_LOT_START");
    }
}
