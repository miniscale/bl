//! 不依赖界面事件循环的展示辅助逻辑：主题色、窗口适配和日志字段拆分。

/// 依次返回主色、悬停色、按下色和浅背景色；未知配色名称回退到紫色。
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

fn luminance(rgb: u32) -> f64 {
    let channel = |byte: u32| {
        let s = f64::from(byte & 255) / 255.;
        if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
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
    let (surface, target, soft) = if dark { (0x191429, 0xffffff, 0x242c3d) }
        else { (0xffffff, 0, 0xf3f5fa) };
    let tint = mix_rgb(surface, raw, if dark { 32 } else { 20 });
    // 同一主色用作按钮底色和强调文字。按最不利背景查找满足 4.5:1 的最小调整量。
    let limit = if dark {
        (luminance(tint).max(luminance(soft)) + 0.05) * 4.5 - 0.05
    } else {
        (luminance(tint).min(luminance(soft)) + 0.05) / 4.5 - 0.05
    };
    let readable = |rgb| if dark { luminance(rgb) >= limit } else { luminance(rgb) <= limit };
    let mut accent = raw;
    if !readable(raw) {
        let (mut lo, mut hi) = (0, 255);
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if readable(mix_rgb(raw, target, mid)) { hi = mid; } else { lo = mid; }
        }
        accent = mix_rgb(raw, target, hi);
    }
    // 纯黑或纯白已无法继续加深或提亮，反向混合以保留交互反馈。
    let toward_surface = mix_rgb(accent, surface, 52);
    let end = if readable(toward_surface) { surface } else { target };
    (accent, mix_rgb(accent, end, 26), mix_rgb(accent, end, 52), tint)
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

pub fn log_detail(line: &crate::logging::LogEntry, rows: &[crate::logging::LogEntry]) -> String {
    use crate::logging::{LogEvent, RequestKind};
    use std::fmt::Write;
    let Some(req) = line.request else { return line.to_string() };
    let kind = match req.kind {
        RequestKind::Poll => "读取与轮询",
        RequestKind::Result => "开奖核对",
        RequestKind::Write => "写操作",
    };
    let mut detail = format!("请求 #{} · {kind}\n{} · 传入参数 {} 项", req.id, req.encoding, req.fields);
    if let Some(path) = req.endpoint {
        let _ = write!(detail, "\n接口路径  {path}");
    }
    if !rows.iter().any(|row| row.request == Some(req)) {
        let _ = write!(detail, "\n\n{}\n当前记录已移出列表。", &**line);
        return detail;
    }
    let mut response = false;
    for row in rows.iter().filter(|row| row.request == Some(req)) {
        let stage = match row.event {
            LogEvent::Queue(_) => "排队",
            LogEvent::Start(_) => "请求准备",
            LogEvent::End(_) => "HTTP 状态",
            LogEvent::Response(_) => { response = true; "响应解析" },
            _ => continue,
        };
        let (time, message) = log_fields(row);
        let _ = write!(detail, "\n\n{stage}    {time}\n{message}");
    }
    if !response {
        detail.push_str("\n\n暂无响应摘要。可在「偏好设置 → 日志」开启「输出网络响应日志」，查看后续请求的业务码和数据结构。");
    }
    detail
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{FeedbackKind, Footer};
    use std::time::{Duration, Instant};

    #[test]
    fn request_detail_isolates_interleaved_calls_and_respects_stage_filters() {
        use crate::{logging::{LogEvent::*, RequestInfo, RequestKind::Poll}, model::{Config, View}};
        let mut view = View::default();
        let mut cfg = Config { log_requests: true, log_responses: true, log_queue: true, ..Default::default() };
        view.configure_logs(cfg.clone().into());
        let first = RequestInfo { id: 18, kind: Poll, encoding: "GET · 查询字符串", fields: 2, endpoint: Some("/test") };
        let second = RequestInfo { id: 19, ..first };
        view.event_with_request(Queue(Poll), Some(first), |_| "排队 10 毫秒");
        view.event_with_request(Start(Poll), Some(first), |_| "天选轮询");
        view.event_with_request(End(Poll), Some(second), |_| "HTTP 502");
        view.event_with_request(End(Poll), Some(first), |_| "HTTP 200");
        view.event_with_request(Response(Poll), Some(first), |_| "业务码 0");
        cfg.log_responses = false;
        view.configure_logs(cfg.into());
        view.event_with_request(Response(Poll), Some(second), |_| -> String { panic!("disabled") });
        view.log("普通日志");
        let rows = view.logs.iter().cloned().collect::<Vec<_>>();
        let detail = log_detail(&rows[0], &rows);
        for value in ["#18", "GET", "/test", "传入参数 2 项", "排队 10 毫秒", "天选轮询", "HTTP 200", "业务码 0"] {
            assert!(detail.contains(value));
        }
        assert!(!detail.contains("HTTP 502") && !detail.contains("普通日志"));
        assert_eq!(log_detail(&rows[4], &rows), detail);
        let expired = log_detail(&rows[3], &[]);
        assert!(expired.contains("HTTP 200") && expired.contains("已移出列表"));
        let other = log_detail(&rows[2], &rows);
        assert!(other.contains("HTTP 502") && other.contains("暂无响应摘要") && !other.contains("业务码 0"));
        assert_eq!(log_detail(&rows[5], &rows), rows[5].to_string());
    }

    #[test]
    fn merged_diagnostics_show_the_latest_request_and_keep_the_scroll_anchor() {
        use crate::{logging::{LogEvent::*, RequestInfo, RequestKind::Poll}, model::{Config, View}};
        let mut view = View::default();
        view.configure_logs(Config { log_requests: true, ..Default::default() }.into());
        let a = RequestInfo { id: 1, kind: Poll, encoding: "GET", fields: 1, endpoint: Some("/test") };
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
        view.event(LogEvent::Room, "房间 123 连接断开，将重连");
        view.event(LogEvent::Medal, "获取任务进度 1/1 · 成功 1 / 跳过 0 / 失败 0 · 本轮结束");
        let line = view.logs.take_warning().unwrap();
        let mut footer = Footer::default();
        assert!(footer.warn(line, Instant::now()));
        let feedback = footer.current.as_ref().unwrap();
        assert!(feedback.is_error() && feedback.message.starts_with("警告"));
        assert!(feedback.message.ends_with(message));
        assert_eq!(view.logs.len(), 4);
        assert!(view.logs.take_warning().is_none());
        view.log(message);
        assert!(view.logs.take_warning().is_some());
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
        footer.show(FeedbackKind::Waiting, "安全退出中", t + Duration::from_secs(22));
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
            assert_eq!(accent_colors("unknown", dark), accent_colors("violet", dark));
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
