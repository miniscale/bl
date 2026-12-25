//! 在界面事件循环之外计算主题色、适配窗口尺寸，并整理日志与请求详情的展示文本。

/// 依次返回主色、悬停色、按下色和衬底色。未知配色名称回退到当前明暗模式的紫色方案。
pub fn accent_colors(name: &str, dark: bool) -> (u32, u32, u32, u32) {
    if let Some(color) = crate::settings::custom_accent(name) {
        return custom_colors(color, dark);
    }
    match (name, dark) {
        ("blue", false) => (0x205bcd, 0x1d4ed8, 0x1e40af, 0xeaf1ff),
        ("blue", true) => (0x8bb6ff, 0xa8c8ff, 0x7199e8, 0x203553),
        ("teal", false) => (0x0f766e, 0x0c655e, 0x0a554f, 0xe5f5f1),
        ("teal", true) => (0x65d5bd, 0x90e5d2, 0x4bbba3, 0x183c37),
        ("rose", false) => (0xbe3467, 0xa82b5b, 0x91234d, 0xfceaf1),
        ("rose", true) => (0xf69bb9, 0xffb4cd, 0xdc82a0, 0x462839),
        ("orange", false) => (0xa54e0e, 0x913f09, 0x803809, 0xfff0e0),
        ("orange", true) => (0xf4b477, 0xffc898, 0xd99b60, 0x453223),
        (_, false) => (0x6545ce, 0x5838be, 0x482ba7, 0xf0ecff),
        (_, true) => (0xb7a1ff, 0xcab9ff, 0x9d87e5, 0x30284b),
    }
}

// 先将三个 sRGB 通道还原为线性值，再加权求相对亮度。直接加权原始字节会算错对比度。
fn luminance(rgb: u32) -> f64 {
    let channel = |byte: u32| {
        let s = f64::from(byte & 255) / 255.;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(rgb >> 16) + 0.7152 * channel(rgb >> 8) + 0.0722 * channel(rgb)
}

fn mix_rgb(from: u32, to: u32, weight: u32) -> u32 {
    let channel = |shift: u32| {
        let a = (from >> shift) & 255;
        let b = (to >> shift) & 255;
        (a * (255 - weight) + b * weight + 127) / 255
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

fn custom_colors(raw: u32, dark: bool) -> (u32, u32, u32, u32) {
    let (surface, target, soft) = if dark {
        (0x191429, 0xffffff, 0x242c3d)
    } else {
        (0xffffff, 0, 0xf3f5fa)
    };
    let tint = mix_rgb(surface, raw, if dark { 32 } else { 20 });
    // 同一主色用作按钮底色和强调文字。按最不利背景查找满足 4.5:1 的最小调整量。
    let limit = if dark {
        (luminance(tint).max(luminance(soft)) + 0.05) * 4.5 - 0.05
    } else {
        (luminance(tint).min(luminance(soft)) + 0.05) / 4.5 - 0.05
    };
    let readable = |rgb| {
        if dark {
            luminance(rgb) >= limit
        } else {
            luminance(rgb) <= limit
        }
    };
    let mut accent = raw;
    if !readable(raw) {
        let (mut lo, mut hi) = (0, 255);
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if readable(mix_rgb(raw, target, mid)) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        accent = mix_rgb(raw, target, hi);
    }
    // 优先朝背景色混合。若变化最大的按下色对比度不足，悬停和按下两种状态一起改向黑或白。
    let toward_surface = mix_rgb(accent, surface, 52);
    let end = if readable(toward_surface) {
        surface
    } else {
        target
    };
    (
        accent,
        mix_rgb(accent, end, 26),
        mix_rgb(accent, end, 52),
        tint,
    )
}

/// 为屏幕边缘和系统栏预留空间；小屏幕优先保证窗口可见，允许低于配置的常规最小尺寸。
pub fn fit_window(width: f32, height: f32, display: Option<(f32, f32)>) -> (f32, f32) {
    let (available_width, available_height) = display.unwrap_or((width + 32., height + 80.));
    (
        width.min((available_width - 32.).max(1.)),
        height.min((available_height - 80.).max(1.)),
    )
}

/// 只拆分开头的方括号前缀，保留消息正文原样；不验证前缀是否为合法时间戳。
/// 不含标准“] ”分隔符的行整体作为消息，不误删正文中的括号。
pub fn log_fields(line: &str) -> (&str, &str) {
    line.strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .unwrap_or(("", line))
}

/// 本次运行的普通日志已由事件源生成显示文案，避免把奖品名当成旧版字段。
pub fn live_log<'a>(
    entry: &'a crate::logging::LogEntry,
    shared: &crate::model::Shared,
) -> std::borrow::Cow<'a, str> {
    if entry.restored || entry.event == crate::logging::LogEvent::Winners {
        display_log(entry, shared)
    } else {
        std::borrow::Cow::Borrowed(entry)
    }
}

/// 只处理程序生成的日志头。保留归档检索键、名单正文和奖品中的原始文字。
pub fn display_log<'a>(line: &'a str, shared: &crate::model::Shared) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    let (_, body) = log_fields(line);
    let Some((before, rest)) = body.split_once("房间 ") else {
        return Cow::Borrowed(line);
    };
    let Some((digits, tail)) = rest.split_once(' ') else {
        return Cow::Borrowed(line);
    };
    let Ok(room) = digits.parse::<u64>() else {
        return Cow::Borrowed(line);
    };
    if room == 0 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Cow::Borrowed(line);
    }
    let stamp = &line[..line.len() - body.len()];
    let lookup = || crate::model::host_label(shared.lock().unwrap().room_host(room));
    if matches!(before, "" | "中奖：" | "中奖明细更新：") {
        let text = match tail.strip_prefix("· ") {
            Some(status @ ("直播中" | "未开播" | "轮播中" | "已闲置降频" | "已恢复正常检查")) => {
                format!("{} · {status}", lookup())
            }
            Some(text) if text.starts_with("未知主播 · ") || text.starts_with("主播  · ") =>
            {
                format!("{} · {}", lookup(), text.split_once(" · ").unwrap().1)
            }
            Some(text) => text.to_owned(),
            None => format!("{} · {tail}", lookup()),
        };
        return Cow::Owned(format!("{stamp}{before}{text}"));
    }
    let Some(text) = tail.strip_prefix("· ") else {
        return Cow::Borrowed(line);
    };
    // 旧版参与结果在主播名后带房间字段。其余场次只允许紧随数字抽奖 ID 的字段。
    let Some((kind, fields)) = before.split_once(' ') else {
        return Cow::Borrowed(line);
    };
    if !matches!(
        kind,
        "抽奖" | "跳过抽奖" | "发现抽奖" | "天选开奖" | "红包开奖"
    ) {
        return Cow::Borrowed(line);
    }
    let fields = fields.strip_prefix("· 抽奖 ").unwrap_or(fields);
    let Some((id, suffix)) = fields.split_once(" · ") else {
        return Cow::Borrowed(line);
    };
    if id.parse::<u64>().is_err() {
        return Cow::Borrowed(line);
    }
    if !suffix.is_empty() {
        let Some((label, host)) = suffix.split_once(" · 主播 ") else {
            return Cow::Borrowed(line);
        };
        let Some(host) = host.strip_suffix(" · ") else {
            return Cow::Borrowed(line);
        };
        if kind != "抽奖"
            || !matches!(label, "参与成功" | "参与被拒绝" | "参与待确认")
            || host.contains(" · ")
        {
            return Cow::Borrowed(line);
        }
        if host.trim().is_empty() {
            return Cow::Owned(format!(
                "{stamp}抽奖 {id} · {label} · {} · {text}",
                lookup()
            ));
        }
    } else if let Some(detail) = text.strip_prefix("主播  · ") {
        return Cow::Owned(format!("{stamp}{before}{} · {detail}", lookup()));
    }
    Cow::Owned(format!("{stamp}{before}{text}"))
}

/// 列表只显示和检索一致的白名单元信息，不能从可能含凭据的详情模板提取地址。
pub fn network_metadata(request: crate::logging::RequestInfo) -> String {
    request.search_suffix().trim_start_matches(" · ").to_owned()
}

/// 点击的可能是排队或发送日志。按请求信息在保留的行中查找正文，不能假设同一请求的各阶段相邻。
pub fn log_response<'a>(
    line: &crate::logging::LogEntry,
    rows: &'a [crate::logging::LogEntry],
) -> Option<&'a str> {
    let request = line.request?;
    rows.iter()
        .filter(|row| row.request == Some(request))
        .find_map(|row| row.response.as_ref().map(|body| body.json()))
}

/// 请求模板随任一同次网络阶段保存；不能依赖相邻行或被筛选后的显示顺序关联。
pub fn log_request_template<'a>(
    line: &crate::logging::LogEntry,
    rows: &'a [crate::logging::LogEntry],
) -> Option<&'a str> {
    let request = line.request?;
    rows.iter()
        .filter(|row| row.request == Some(request))
        .find_map(|row| row.request_template.as_deref())
}

#[cfg(test)]
mod request_template_lookup_tests {
    use super::log_request_template;
    use crate::{
        logging::{LogEvent, RequestInfo, RequestKind},
        model::{Config, View},
    };
    use std::sync::Arc;

    #[test]
    fn template_is_associated_only_with_the_same_request_info() {
        let mut view = View::default();
        view.configure_logs(Arc::new(Config {
            log_level: "all".into(),
            log_requests: true,
            log_request_start: true,
            log_request_end: true,
            ..Default::default()
        }));
        let first = RequestInfo {
            id: 100,
            encoding: "POST · 表单",
            endpoint: Some("/x/relation/modify"),
            kind: RequestKind::Write,
            fields: 3,
            lookup: Default::default(),
        };
        let other = RequestInfo { id: 101, ..first };
        view.event_with_request(LogEvent::Start(RequestKind::Write), Some(first), |_| {
            "first start"
        });
        view.event_with_request_template(
            LogEvent::End(RequestKind::Write),
            Some(first),
            Some(Arc::from("safe request template")),
            |_| "first end",
        );
        view.event_with_request(LogEvent::Start(RequestKind::Write), Some(other), |_| {
            "other start"
        });
        let rows = view.logs.iter().cloned().collect::<Vec<_>>();
        assert_eq!(
            log_request_template(&rows[0], &rows),
            Some("safe request template")
        );
        assert_eq!(log_request_template(&rows[2], &rows), None);
        assert_eq!(log_request_template(&rows[2], &rows[..2]), None);
    }
}

/// 只有打开弹窗时才排版。限制缩进展开后的大小，剪贴板直接使用完整的脱敏 JSON。
pub fn response_preview(json: &str) -> String {
    const LIMIT: usize = 64 * 1024;
    if json.len() <= LIMIT {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(json) {
            let mut bytes = vec![0; LIMIT];
            let mut out = bytes.as_mut_slice();
            if serde_json::to_writer_pretty(&mut out, &value).is_ok() {
                let used = LIMIT - out.len();
                bytes.truncate(used);
                return String::from_utf8(bytes).unwrap();
            }
        }
        // 原文未超限但无法解析或缩进后超限时，展示整段原文，避免留下半截格式化结果。
        return json.to_owned();
    }
    format!(
        "仅预览前 64 KiB，点击「复制响应」获取完整 JSON。\n\n{}…",
        &json[..json.floor_char_boundary(LIMIT)]
    )
}

/// 按日志顺序拼接请求各阶段的摘要。区分整组已移出、尚无响应摘要和只有摘要三种情况。
pub fn log_detail(line: &crate::logging::LogEntry, rows: &[crate::logging::LogEntry]) -> String {
    use crate::logging::{LogEvent, RequestKind};
    use std::fmt::Write;
    let Some(req) = line.request else {
        return line.to_string();
    };
    let kind = match req.kind {
        RequestKind::Poll => "读取与轮询",
        RequestKind::Result => "开奖核对",
        RequestKind::Write => "写操作",
    };
    let mut detail = format!(
        "请求 #{} · {kind}\n{} · 传入参数 {} 项",
        req.id, req.encoding, req.fields
    );
    if let Some(path) = req.endpoint {
        let _ = write!(detail, "\n接口路径  {path}");
    }
    if let Some(room) = req.lookup.room_id {
        let _ = write!(detail, "\n关联房间  {room}");
    }
    if let Some(lottery) = req.lookup.lottery_id {
        let _ = write!(detail, "\n关联抽奖  {lottery}");
    }
    if !rows.iter().any(|row| row.request == Some(req)) {
        let _ = write!(detail, "\n\n{}\n当前记录已移出列表。", &**line);
        return detail;
    }
    let mut response = false;
    let mut summary_only = false;
    for row in rows.iter().filter(|row| row.request == Some(req)) {
        let stage = match row.event {
            LogEvent::Queue(_) => "排队",
            LogEvent::Start(_) => "请求准备",
            LogEvent::End(_) => "HTTP 状态",
            LogEvent::Response(_) => {
                response = true;
                summary_only = row.response.is_none();
                "响应解析"
            }
            _ => continue,
        };
        let (time, message) = log_fields(row);
        let _ = write!(detail, "\n\n{stage}    {time}\n{message}");
    }
    if !response {
        detail.push_str(
            "\n\n暂无响应摘要。请确认已开启「输出网络响应日志」，并在收到响应后重新打开详情。",
        );
    } else if summary_only {
        detail.push_str("\n\n本次未保留正文。在「偏好设置 → 日志」关闭「仅显示结构摘要」并保存，可查看和复制后续有效 JSON 响应。");
    }
    detail
}

#[cfg(test)]
mod tests {
    use super::super::{FeedbackKind, Footer};
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn room_headers_use_names_without_editing_prizes_or_winners() {
        let shared = crate::model::Shared::default();
        shared
            .lock()
            .unwrap()
            .rooms
            .push(crate::model::RoomSnapshot {
                source: 631,
                id: 41682,
                name: " 星河 ".into(),
                ..Default::default()
            });
        for (raw, expected) in [
            ("房间 631 连接错误 10054", "主播 星河 · 连接错误 10054"),
            ("房间 41682 · 直播中", "主播 星河 · 直播中"),
            (
                "房间 41682 · 主播 旧名 · 房间 99 · 奖品",
                "主播 旧名 · 房间 99 · 奖品",
            ),
            ("房间 631 · 未知主播 · 连接超时", "主播 星河 · 连接超时"),
            ("房间 999 状态查询失败", "未知主播 · 状态查询失败"),
            (
                "中奖：房间 631 · 抽奖 42 · 主播 星河 · 抱枕",
                "中奖：抽奖 42 · 主播 星河 · 抱枕",
            ),
            (
                "跳过抽奖 42 · 房间 631 · 主播  · 已结束",
                "跳过抽奖 42 · 主播 星河 · 已结束",
            ),
            (
                "抽奖 42 · 参与成功 · 主播 星河 · 房间 631 · 奖品",
                "抽奖 42 · 参与成功 · 主播 星河 · 奖品",
            ),
            (
                "红包开奖 · 抽奖 42 · 房间 631 · 完整名单 1 人 · 星河\nUID 8 · 房间 88 · 小八",
                "红包开奖 · 抽奖 42 · 完整名单 1 人 · 星河\nUID 8 · 房间 88 · 小八",
            ),
        ] {
            let line = format!("[时间] {raw}");
            assert_eq!(display_log(&line, &shared), format!("[时间] {expected}"));
        }
        for raw in [
            "奖品 房间 123 · 保留",
            "抽奖 42 · 参与成功 · 主播 星河 · 奖品 · 房间 88 · 保留",
            "房间 +42 · 标题",
        ] {
            assert_eq!(display_log(raw, &shared), raw);
        }
    }

    #[test]
    fn request_detail_isolates_interleaved_calls_and_respects_stage_filters() {
        use crate::{
            logging::{LogEvent::*, RequestInfo, RequestKind::Poll},
            model::{Config, View},
        };
        let mut view = View::default();
        let mut cfg = Config {
            log_requests: true,
            log_responses: true,
            log_queue: true,
            ..Default::default()
        };
        view.configure_logs(cfg.clone().into());
        let first = RequestInfo {
            id: 18,
            kind: Poll,
            encoding: "GET · 查询字符串",
            fields: 2,
            endpoint: Some("/test"),
            lookup: crate::logging::RequestLookup {
                room_id: Some(41682),
                lottery_id: Some(29212676),
            },
        };
        let second = RequestInfo { id: 19, ..first };
        view.event_with_request(Queue(Poll), Some(first), |_| "排队 10 毫秒");
        view.event_with_request(Start(Poll), Some(first), |_| "天选轮询");
        view.event_with_request(End(Poll), Some(second), |_| "HTTP 502");
        view.event_with_request(End(Poll), Some(first), |_| "HTTP 200");
        view.event_with_request(Response(Poll), Some(first), |_| "业务码 0");
        cfg.log_responses = false;
        view.configure_logs(cfg.into());
        view.event_with_request(Response(Poll), Some(second), |_| -> String {
            panic!("disabled")
        });
        view.log("普通日志");
        let rows = view.logs.iter().cloned().collect::<Vec<_>>();
        let detail = log_detail(&rows[0], &rows);
        for value in [
            "#18",
            "GET",
            "/test",
            "传入参数 2 项",
            "关联房间  41682",
            "关联抽奖  29212676",
            "排队 10 毫秒",
            "天选轮询",
            "HTTP 200",
            "业务码 0",
        ] {
            assert!(detail.contains(value));
        }
        assert!(!detail.contains("HTTP 502") && !detail.contains("普通日志"));
        assert_eq!(log_detail(&rows[4], &rows), detail);
        let expired = log_detail(&rows[3], &[]);
        assert!(expired.contains("HTTP 200") && expired.contains("已移出列表"));
        let other = log_detail(&rows[2], &rows);
        assert!(
            other.contains("HTTP 502")
                && other.contains("暂无响应摘要")
                && !other.contains("业务码 0")
        );
        assert_eq!(log_detail(&rows[5], &rows), rows[5].to_string());
    }

    #[test]
    fn response_copy_keeps_full_json_for_each_request_separate_from_preview_and_summary() {
        use crate::{
            logging::{LogEvent::*, RequestInfo, RequestKind::Poll, ResponseBody},
            model::{Config, View},
        };
        let mut view = View::default();
        view.configure_logs(
            Config {
                log_requests: true,
                log_responses: true,
                log_response_summary: false,
                log_detail_limit: 256,
                ..Default::default()
            }
            .into(),
        );
        let a = RequestInfo {
            id: 10,
            kind: Poll,
            encoding: "GET",
            fields: 1,
            endpoint: None,
            lookup: Default::default(),
        };
        let b = RequestInfo { id: 11, ..a };
        view.event_with_request(Start(Poll), Some(a), |_| "开始");
        view.event_with_request(End(Poll), Some(b), |_| "HTTP 200");
        let large = serde_json::json!({"code":0,"data":"测试".repeat(12000)});
        let small = serde_json::json!({"code":0,"data":null});
        view.log_response(b, Some(ResponseBody::sanitized(&small)), |_| "响应".into());
        view.log_response(a, Some(ResponseBody::sanitized(&large)), |_| "响应".into());
        let rows = view.logs.iter().cloned().collect::<Vec<_>>();
        assert_eq!(rows.len(), 4);
        let copied = log_response(&rows[0], &rows).unwrap();
        assert_eq!(copied, large.to_string());
        assert_eq!(log_response(&rows[3], &rows), Some(copied));
        assert!(response_preview(copied).contains("仅预览"));
        assert!(!log_detail(&rows[0], &rows).contains("测试"));
        assert_eq!(log_response(&rows[1], &rows).unwrap(), small.to_string());
        assert!(response_preview(log_response(&rows[2], &rows).unwrap()).contains("\n  \"code\""));
        assert_eq!(log_response(&rows[0], &rows[..3]), None);
    }

    #[test]
    fn request_template_copy_matches_interleaved_stages_by_request_identity() {
        use crate::{
            logging::{LogEvent::*, RequestInfo, RequestKind::Poll},
            model::{Config, View},
        };
        use std::sync::Arc;

        let mut view = View::default();
        view.configure_logs(
            Config {
                log_requests: true,
                ..Default::default()
            }
            .into(),
        );
        let first = RequestInfo {
            id: 31,
            kind: Poll,
            encoding: "GET",
            fields: 1,
            endpoint: Some("/test"),
            lookup: Default::default(),
        };
        let interleaved = RequestInfo { id: 32, ..first };
        view.event_with_request_template(Start(Poll), Some(first), None, |_| "first start");
        view.event_with_request_template(
            Start(Poll),
            Some(interleaved),
            Some(Arc::<str>::from("wrong request template")),
            |_| "interleaved",
        );
        view.event_with_request_template(
            End(Poll),
            Some(first),
            Some(Arc::<str>::from("safe first template")),
            |_| "first end",
        );

        let rows = view.logs.iter().cloned().collect::<Vec<_>>();
        assert_eq!(
            log_request_template(&rows[0], &rows).unwrap(),
            "safe first template"
        );
        assert_eq!(
            log_request_template(&rows[2], &rows).unwrap(),
            "safe first template"
        );
        assert_eq!(
            log_request_template(&rows[1], &rows).unwrap(),
            "wrong request template"
        );
        assert_eq!(log_request_template(&rows[1], &rows[..1]), None);
        assert_eq!(log_request_template(&rows[1], &[]), None);
    }

    #[test]
    fn merged_diagnostics_show_the_latest_request_and_keep_the_scroll_anchor() {
        use crate::{
            logging::{LogEvent::*, RequestInfo, RequestKind::Poll},
            model::{Config, View},
        };
        let mut view = View::default();
        view.configure_logs(
            Config {
                log_requests: true,
                ..Default::default()
            }
            .into(),
        );
        let a = RequestInfo {
            id: 1,
            kind: Poll,
            encoding: "GET",
            fields: 1,
            endpoint: Some("/test"),
            lookup: Default::default(),
        };
        let b = RequestInfo { id: 2, ..a };
        view.event_with_request(Start(Poll), Some(a), |_| "同名请求");
        let anchor = view.logs[0].id;
        view.event_with_request(Start(Poll), Some(b), |_| "同名请求");
        view.event_with_request(End(Poll), Some(a), |_| "HTTP 502");
        view.event_with_request(End(Poll), Some(b), |_| "HTTP 200");
        let rows = view.logs.iter().cloned().collect::<Vec<_>>();
        assert_eq!(rows[0].id, anchor);
        let detail = log_detail(&rows[0], &rows);
        assert!(detail.contains("#2") && detail.contains("×2") && detail.contains("HTTP 200"));
        assert!(!detail.contains("HTTP 502"));
    }

    #[test]
    fn footer_shows_latest_warning_once_even_if_a_retry_or_summary_follows() {
        use crate::{logging::LogEvent, model::View};
        let mut view = View::default();
        let message = "批量房间状态查询失败，30秒后重试：网络连接失败或超时";
        view.log("房间 123 连接错误：网络连接失败或超时");
        view.log(message);
        let warning_id = view.logs.back().unwrap().id;
        view.event(LogEvent::Room, "房间 123 连接断开，将重连");
        view.event(
            LogEvent::Medal,
            "获取任务进度 1/1 · 成功 1 / 跳过 0 / 失败 0 · 本轮结束",
        );
        let line = view.logs.take_warning().unwrap();
        let mut footer = Footer::default();
        assert!(footer.warn(line, Instant::now()));
        let feedback = footer.current.as_ref().unwrap();
        assert!(feedback.is_error() && feedback.message.starts_with("警告"));
        assert!(feedback.message.ends_with(message));
        assert_eq!(
            feedback.target,
            Some(crate::notification::Target::Log(warning_id))
        );
        assert_eq!(view.logs.len(), 4);
        assert!(view.logs.take_warning().is_none());
        view.log(message);
        assert!(view.logs.take_warning().is_some());
    }

    #[test]
    fn footer_event_notification_keeps_target_and_pauses_while_hovered() {
        use crate::{
            model::{Config, View},
            notification::{enqueue, Kind, Target},
        };
        let cfg = Config {
            notifications_enabled: false,
            notify_discovery: true,
            ..Default::default()
        };
        let mut view = View::default();
        let key = crate::notification::RecordId {
            uid: 1,
            room: 27,
            red: true,
            id: 3,
        };
        enqueue(&mut view, &cfg, Kind::Discovery(key), "新抽奖", "礼物");
        let mut footer = Footer::default();
        let t = Instant::now();
        footer.show_notice(&view.notifications[0], t);
        let feedback = footer.current.as_ref().unwrap();
        assert_eq!(feedback.target, Some(Target::Record(key)));
        assert_eq!(feedback.message, "新抽奖 · 礼物");
        assert!(!footer.accepts_warning());
        footer.hover(true, t + Duration::from_secs(2));
        assert!(!footer.expire(t + Duration::from_secs(12)));
        footer.hover(false, t + Duration::from_secs(12));
        assert!(footer.expire(t + Duration::from_secs(18)));
        assert!(footer.accepts_warning());
        enqueue(&mut view, &cfg, Kind::Stopped(42), "监控已停止", "");
        footer.show_notice(&view.notifications[0], t);
        let warning = footer.current.as_ref().unwrap();
        assert!(warning.is_error());
        assert_eq!(warning.message, "监控已停止");
        assert_eq!(warning.target, Some(Target::Log(42)));
    }

    #[test]
    fn footer_expires_once_and_replacement_has_its_own_deadline() {
        let mut footer = Footer::default();
        let t = Instant::now();
        footer.show(FeedbackKind::Info, "就绪", t);
        assert!(!footer.expire(t + Duration::from_millis(3999)));
        assert!(footer.expire(t + Duration::from_secs(4)));
        assert!(footer.current.is_none());
        assert!(!footer.expire(t + Duration::from_secs(5)));
        footer.show(FeedbackKind::Info, "保存成功", t + Duration::from_secs(6));
        footer.show(FeedbackKind::Error, "操作失败", t + Duration::from_secs(9));
        assert!(!footer.expire(t + Duration::from_secs(10)));
        assert!(!footer.accepts_warning());
        assert!(footer.expire(t + Duration::from_secs(21)));
        assert!(footer.accepts_warning());
        footer.show(
            FeedbackKind::Waiting,
            "安全退出中",
            t + Duration::from_secs(22),
        );
        assert!(!footer.expire(t + Duration::from_secs(100)));
        assert!(!footer.accepts_warning());
    }

    #[test]
    fn repeated_warning_ignores_timestamp_without_extending_visibility_or_cooldown() {
        let mut footer = Footer::default();
        let t = Instant::now();
        assert!(footer.warn("[20:04:00] 网络超时".into(), t));
        assert!(!footer.warn("[20:04:07] 网络超时".into(), t + Duration::from_secs(7)));
        assert!(footer.expire(t + Duration::from_secs(8)));
        assert!(!footer.warn("[20:04:30] 网络超时".into(), t + Duration::from_secs(30)));
        assert!(footer.current.is_none());
        assert!(footer.warn("[20:05:00] 网络超时".into(), t + Duration::from_secs(60)));
        assert!(footer.warn("[20:05:01] 账号异常".into(), t + Duration::from_secs(61)));
    }

    #[test]
    fn footer_hover_preserves_remaining_time_and_defers_warnings() {
        let mut footer = Footer::default();
        let t = Instant::now();
        footer.show(FeedbackKind::Info, "已复制", t);
        footer.hover(true, t + Duration::from_secs(3));
        assert!(!footer.accepts_warning());
        assert!(!footer.expire(t + Duration::from_secs(20)));
        footer.hover(false, t + Duration::from_secs(20));
        assert!(footer.accepts_warning());
        assert!(!footer.expire(t + Duration::from_millis(20999)));
        assert!(footer.expire(t + Duration::from_secs(21)));
    }

    #[test]
    fn all_accents_contrast_with_button_text_and_tinted_labels() {
        for &(name, _) in crate::settings::ACCENT_OPTIONS {
            for dark in [false, true] {
                let (accent, _, _, tint) = accent_colors(name, dark);
                let a = luminance(accent);
                for surface in [tint, if dark { 0x191429 } else { 0xffffff }] {
                    let b = luminance(surface);
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(ratio >= 4.5, "{name}, dark={dark}, contrast={ratio}");
                }
            }
        }
    }

    #[test]
    fn custom_accent_states_stay_readable_in_both_modes() {
        for dark in [false, true] {
            let foreground = if dark { 0x191429 } else { 0xffffff };
            let soft = if dark { 0x242c3d } else { 0xf3f5fa };
            let contrast = |a, b| {
                let (a, b) = (luminance(a), luminance(b));
                (a.max(b) + 0.05) / (a.min(b) + 0.05)
            };
            for r in (0..=255).step_by(17) {
                for g in (0..=255).step_by(17) {
                    for b in (0..=255).step_by(17) {
                        let raw = (r << 16) | (g << 8) | b;
                        let hex = format!("#{raw:06X}");
                        let (accent, hover, active, tint) = accent_colors(&hex, dark);
                        for color in [accent, hover, active] {
                            assert!(contrast(color, foreground) >= 4.5, "{hex} dark={dark}");
                        }
                        for surface in [soft, tint] {
                            assert!(contrast(accent, surface) >= 4.5, "{hex} dark={dark}");
                        }
                        assert!(accent != hover && hover != active && active != accent);
                    }
                }
            }
            assert_eq!(
                accent_colors("unknown", dark),
                accent_colors("violet", dark)
            );
        }
        assert_eq!(accent_colors("#003c66", false).0, 0x003c66);
        assert_eq!(accent_colors("#FFCC00", true).0, 0xffcc00);
    }

    #[test]
    fn requested_window_fits_small_and_large_displays() {
        assert_eq!(fit_window(1200., 820., Some((1920., 1080.))), (1200., 820.));
        assert_eq!(fit_window(2560., 1600., Some((1366., 768.))), (1334., 688.));
        assert_eq!(fit_window(960., 640., Some((910., 512.))), (878., 432.));
        assert_eq!(fit_window(1200., 820., Some((683., 384.))), (651., 304.));
        assert_eq!(fit_window(960., 640., None), (960., 640.));
    }

    #[test]
    fn logs_split_only_the_leading_prefix_and_keep_the_complete_message() {
        let message = "房间 123  原始  消息\n[后续] detail ] 保留";
        let line = format!("[2026-12-12 19:33:32] {message}");
        assert_eq!(log_fields(&line), ("2026-12-12 19:33:32", message));
        for line in [
            "",
            "没有时间的原始日志",
            "前文 [2026-12-12 19:33:32] 保留",
            "[2026-12-12 19:33:32]缺少分隔空格",
            "[未闭合的日志",
        ] {
            assert_eq!(log_fields(line), ("", line));
        }
    }
}
