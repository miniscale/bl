//! 日志脱敏共用的敏感关键词与 JSON 敏感字段判定。
//!
//! logging 的响应正文脱敏与 log_archive 的文本二次脱敏共用关键词和字段规则。
//! 显式 URL 协议前缀检查留在 log_archive::redact；共享关键词“//”也会命中通常的 URL。
//! 此处按特征保守匹配，不解析凭据或链接结构；响应正文和归档文本各自决定替换的粒度。

/// 文本命中任意片段即视为敏感。不区分 ASCII 大小写，按原始文本做子串匹配。
// 不要求词边界；字段或值只要包含其中片段就可能被整体隐藏，以免遗漏夹在说明里的凭据。
pub(crate) const SENSITIVE_MARKERS: &[&str] = &[
    "cookie", "sessdata", "bili_jct", "dedeuserid", "buvid", "csrf", "authorization",
    "bearer ", "token", "w_rid", "wts=", "access_key", "accesskey", "appkey", "signature",
    "sign=", "sign%3d", "\"sign\"", "password", "secret", "session_id", "bili_ticket",
    "//", "sign:", "access_token", "sessionid", "bilijct", "biliticket", "api_key",
];

/// 键名去掉 `-` 和 `_` 并转为 ASCII 小写后等于这些短名时，无论值是什么都整体隐藏。
const SENSITIVE_FIELDS: &[&str] = &[
    "key", "sign", "wts", "wrid", "wbiimg", "session", "sessionid",
    "apikey", "auth", "passwd", "refreshkey", "privatekey", "b3", "b4",
];

/// 原样文本是否包含敏感关键词。只做 ASCII 小写，不去分隔符。
pub(crate) fn contains_sensitive_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    SENSITIVE_MARKERS.iter().any(|marker| lower.contains(marker))
}

/// JSON 字段名是否需要整体隐藏：原始键名和去掉 `-`/`_` 的键名都参与关键词匹配，
/// 再去匹配显式的短字段名。
// 分隔符归一化仅用于字段名，普通字符串不做同样处理；两个入口的边界应分别由测试固定。
pub(crate) fn is_sensitive_field(key: &str) -> bool {
    let name = key.to_ascii_lowercase().replace(['-', '_'], "");
    contains_sensitive_marker(key)
        || contains_sensitive_marker(&name)
        || SENSITIVE_FIELDS.contains(&name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_markers_cover_both_redaction_call_sites() {
        // 原 logging 的敏感词与 log_archive 的非 URL 敏感词都必须继续命中，不能因合并而削弱。
        let markers = [
            "Cookie: x", "SESSDATA=x", "bili_jct=x", "DedeUserID=x", "buvid=x", "csrf=x",
            "authorization: x", "bearer x", "token=x", "w_rid=x", "wts=x", "access_key=x",
            "accesskey=x", "appkey=x", "signature=x", "sign=x", "sign%3d=x", "\"sign\":x",
            "sign:x", "password=x", "secret=x", "session_id=x", "bili_ticket=x", "//x",
            "access_token=x", "sessionid=x", "bilijct=x", "biliticket=x", "api_key=x",
        ];
        for input in markers {
            assert!(contains_sensitive_marker(input), "{input}");
        }
        for clean in ["room_id=123", "中文标题", "watching", "design", "normal text"] {
            assert!(!contains_sensitive_marker(clean), "{clean}");
        }
    }

    #[test]
    fn field_matching_keeps_ascii_case_folding_and_separator_removal() {
        // 键名允许大小写及连字符变体；值只做 ASCII 大小写折叠，不能误以为也会去掉分隔符。
        for key in ["Access-Key", "ACCESS_KEY", "wbi-img", "Refresh-Token", "W_rid", "passwd", "Api-Key", "b_3", "b-4"] {
            assert!(is_sensitive_field(key), "{key}");
        }
        for key in ["room_id", "title", "code", "data", "roomId"] {
            assert!(!is_sensitive_field(key), "{key}");
        }
        assert!(contains_sensitive_marker("SESSDATA=x"));
        assert!(contains_sensitive_marker("sessdata=x"));
        assert!(!contains_sensitive_marker("sess-data=x"));
    }

    #[test]
    fn response_and_archive_redaction_share_markers_and_keep_archive_url_rule() {
        // logging 的响应脱敏：隐藏关键词命中的值，保留普通字段与合法结构。
        let original = serde_json::json!({
            "code": 0,
            "Access-Key": "private",
            "room_id": 123,
            "nested": {"api_key": "private"},
            "list": ["SESSDATA=private", "session_id=private", "bili_ticket=private"],
            "note": "ordinary text",
        });
        let body = crate::logging::ResponseBody::sanitized(&original);
        assert!(!body.json().contains("private"));
        let clean: serde_json::Value = serde_json::from_str(body.json()).unwrap();
        assert_eq!(clean["room_id"], 123);
        assert_eq!(clean["note"], "ordinary text");

        // 归档行的二次脱敏：logging 独有、归档原先没有的关键词也必须隐藏；
        // 显式 URL 协议前缀规则仍在归档侧，共享“//”也可触发；普通中文文本不应被误伤。
        for secret in [
            "api_key=private",
            "secret=private",
            "session_id=private",
            "bili_ticket=private",
            "access_token=private",
            "accesskey=private",
            "https://example.org/path",
            "http://example.org/path",
            "wss://example.org/path",
        ] {
            let mut line = format!("[2026-01-01 00:00:00] 远端消息 {secret}");
            crate::log_archive::redact(&mut line);
            assert!(!line.contains("private") && !line.contains("example.org"), "{secret} -> {line}");
            assert_eq!(line, "[2026-01-01 00:00:00] [已隐藏可能包含凭据或链接的内容]", "{secret}");
        }
        let mut ordinary = String::from("[2026-01-01 00:00:00] 请求摘要 正常消息");
        crate::log_archive::redact(&mut ordinary);
        assert_eq!(ordinary, "[2026-01-01 00:00:00] 请求摘要 正常消息");
    }
}
