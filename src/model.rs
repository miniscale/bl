//! 配置、房间展示快照及监控线程与界面共享的内存状态。
//!
//! 持久化配置不含 Cookie；账号凭据由存储模块单独加密保存。
//! 时间判断使用 Unix 秒，日志显示则使用 Windows 当前本地时间。
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// 跨线程共享视图。持锁期间只更新或复制内存数据，不在锁内等待网络请求。
pub type Shared = Arc<Mutex<View>>;
/// 可持久化的用户配置。缺失字段采用默认值，以兼容旧版配置。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 用户输入的房间号，可能包含短号；规范房间号在监控查询后确定。
    pub rooms: Vec<u64>,
    #[serde(skip_serializing_if="Vec::is_empty")]
    pub live_notice_rooms: Vec<u64>,
    pub notify_live: bool,
    pub notify_joined: bool,
    pub notify_failed: bool,
    pub red_poll_seconds: u64,
    pub offline_red: bool,
    pub idle_enabled: bool,
    pub idle_after_seconds: u64,
    pub idle_poll_seconds: u64,
    pub join_window_seconds: u64,
    pub urgent_join_seconds: u64,
    pub result_backoff: bool,
    /// 已开播房间的轮询间隔，单位为秒，并非所有房间完成一轮的时间保证。
    pub poll_seconds: u64,
    /// 同一账号共享的 HTTP 请求起始间隔，单位为毫秒。
    pub request_gap_ms: u64,
    /// 界面记录显示上限，不改变账本容量和防重依据。
    pub history_display_limit: u64,
    pub history_retention_days: u64,
    pub close_to_tray: bool,
    pub notifications_enabled: bool,
    pub notify_win: bool,
    pub notify_discovery: bool,
    pub discovery_kind: String,
    pub notify_stopped: bool,
    pub notification_sound: bool,
    pub notification_duration: String,
    pub notification_background_only: bool,
    // 三种自动写操作各自授权；旧配置缺失字段时均保持关闭。
    pub auto_anchor: bool,
    pub auto_red: bool,
    pub auto_follow: bool,
    // 日志筛选只影响后续一般日志，不影响监控结果、错误记录和系统通知。
    pub log_limit: usize,
    /// SQLite 参与状态日志和勋章任务摘要的保留天数，0 表示永久保留。
    pub db_log_retention_days: u64,
    pub log_level: String,
    pub log_running: bool,
    pub log_monitor: bool,
    pub log_discovery: bool,
    pub log_join: bool,
    pub log_skipped: bool,
    pub log_ended: bool,
    pub log_room_status: bool,
    pub log_room_events: bool,
    pub log_medal: bool,
    pub log_requests: bool,
    pub log_request_start: bool,
    pub log_request_end: bool,
    pub log_queue: bool,
    pub log_network_poll: bool,
    pub log_network_result: bool,
    pub log_network_write: bool,
    pub log_responses: bool,
    pub log_response_summary: bool,
    pub log_smart_retention: bool,
    pub log_merge_repeats: bool,
    pub log_detail_limit_enabled: bool,
    pub log_detail_limit: usize,
    pub log_auto_scroll: bool,
    // 以下参数仅控制界面外观或刷新，不改变后台轮询频率。
    pub ui_refresh_seconds: u64,
    pub window_width: u64,
    pub window_height: u64,
    pub start_maximized: bool,
    /// 是否在当前 Windows 用户登录时启动本程序。
    pub start_with_windows: bool,
    pub ui_font_size: u64,
    pub compact_layout: bool,
    /// 记录网格的行、列间距，单位为逻辑像素。
    pub record_card_gap: u64,
    pub theme_mode: String,
    pub accent_color: String,
    /// 是否主动补查结果；关闭后仍接收弹幕证据并归档超过补查期限的记录。
    pub result_check_enabled: bool,
    /// 每条参与记录的最小补查间隔，单位为秒，仍受全局限速约束。
    pub result_check_seconds: u64,
    /// 弹幕连接总上限；零表示只轮询，不建立实时连接。
    pub websocket_limit: usize,
    /// 未开播或尚未确认状态的房间复查间隔，单位为秒。
    pub offline_poll_seconds: u64,
    /// 发送参与或关注请求时所需的最短剩余秒数，零不额外增加门槛。
    pub min_remaining_seconds: u64,
    // 关键词按逗号或换行分隔，区分大小写；排除条件先于仅参与条件。
    pub exclude_keywords: String,
    pub include_keywords: String,
    // 资格过滤只收紧参与策略，不代表已经核实账号具备相应官方资格。
    pub ignore_fans_club: bool,
    pub ignore_follow: bool,
    pub ignore_medal: bool,
    pub ignore_guard: bool,
    pub ignore_level: bool,
}
impl Default for Config {
    fn default() -> Self { Self { rooms: vec![], poll_seconds: 60, request_gap_ms: 1500, history_display_limit: 300, history_retention_days: 0, close_to_tray: true, notifications_enabled: true, notify_win: true, notify_discovery: false, notify_stopped: true, notification_sound: true, notification_background_only: false, auto_anchor: false, auto_red: false, auto_follow: false,
        live_notice_rooms:vec![], notify_live:true, notify_joined:false, notify_failed:false, discovery_kind:"both".into(),
        notification_duration:"system".into(),
        red_poll_seconds:60, offline_red:false, result_backoff:true,
        idle_enabled:false, idle_after_seconds:600, idle_poll_seconds:240, join_window_seconds:0, urgent_join_seconds:30,
        log_limit: 300, db_log_retention_days: 30, log_level: "all".into(), log_running: true, log_monitor: true,
        log_discovery: true, log_join: true, log_skipped: true, log_ended: false,
        log_room_status: false, log_room_events: true, log_medal: true,
        log_requests: false, log_request_start: true, log_request_end: true, log_queue: false,
        log_network_poll: true, log_network_result: true, log_network_write: true,
        log_responses: false, log_response_summary: true, log_smart_retention: false,
        log_merge_repeats: true, log_detail_limit_enabled: true, log_detail_limit: 4000,
        log_auto_scroll: true, ui_refresh_seconds: 1, window_width: 1200, window_height: 820, start_maximized: false, start_with_windows: false, ui_font_size: 14, compact_layout: true, record_card_gap: 8, theme_mode: "system".into(), accent_color: "violet".into(), result_check_enabled: true, result_check_seconds: 30, websocket_limit: 16, offline_poll_seconds: 240, min_remaining_seconds: 0, exclude_keywords: String::new(), include_keywords: String::new(), ignore_fans_club: false, ignore_follow: false, ignore_medal: false, ignore_guard: false, ignore_level: false } }
}
impl Config {
    /// 统一校验并规范化配置：房间排序去重，数值限制在范围内，非法枚举或长文本报错。
    /// 手动编辑及导入时的严格越界拒绝由 settings 模块先行完成。
    pub fn validate(&mut self) -> anyhow::Result<()> {
        self.rooms.sort_unstable(); self.rooms.dedup();
        self.live_notice_rooms.sort_unstable();self.live_notice_rooms.dedup();
        self.live_notice_rooms.retain(|id|self.rooms.binary_search(id).is_ok());
        anyhow::ensure!(["both","anchor","red"].contains(&self.discovery_kind.as_str()), "发现提醒类别无效");
        anyhow::ensure!(["system","short","long"].contains(&self.notification_duration.as_str()), "通知显示时长无效");
        self.red_poll_seconds=self.red_poll_seconds.clamp(10,600);
        self.idle_after_seconds=self.idle_after_seconds.clamp(60,600);
        self.idle_poll_seconds=self.idle_poll_seconds.clamp(30,600);
        self.join_window_seconds=self.join_window_seconds.min(3600);
        self.urgent_join_seconds=self.urgent_join_seconds.clamp(5,120);
        anyhow::ensure!(self.rooms.len() <= 1000 && self.rooms.iter().all(|x| *x > 0), "房间号必须大于0，最多1000个");
        self.poll_seconds = self.poll_seconds.clamp(10,600);
        self.request_gap_ms = self.request_gap_ms.clamp(1500,10000);
        self.history_display_limit = self.history_display_limit.clamp(20,1000);
        self.history_retention_days = self.history_retention_days.min(crate::database::MAX_RETENTION_DAYS);
        self.db_log_retention_days = self.db_log_retention_days.min(crate::database::MAX_RETENTION_DAYS);
        self.log_limit = self.log_limit.clamp(crate::logging::MIN_LOG_LIMIT,crate::logging::MAX_LOG_LIMIT);
        self.log_detail_limit = self.log_detail_limit.clamp(256,32768);
        anyhow::ensure!(["all","normal","important"].contains(&self.log_level.as_str()), "日志详细程度无效");
        self.ui_refresh_seconds = self.ui_refresh_seconds.clamp(1,10);
        self.window_width = self.window_width.clamp(960,2560);
        self.window_height = self.window_height.clamp(640,1600);
        self.ui_font_size = self.ui_font_size.clamp(12,18);
        self.record_card_gap = self.record_card_gap.min(24);
        anyhow::ensure!(["system","light","dark"].contains(&self.theme_mode.as_str()), "主题模式无效");
        crate::settings::validate_accent(&self.accent_color)?;
        self.websocket_limit = self.websocket_limit.min(16);
        self.offline_poll_seconds = self.offline_poll_seconds.clamp(30,3600);
        self.min_remaining_seconds = self.min_remaining_seconds.min(3600);
        self.result_check_seconds = self.result_check_seconds.clamp(10,3600);
        anyhow::ensure!(self.exclude_keywords.chars().count() <= 500, "排除关键词最多500字");
        anyhow::ensure!(self.include_keywords.chars().count() <= 500, "仅参与关键词最多500字");
        Ok(())
    }
}
/// 房间的只读展示信息，不携带后台调度器的截止时间或任务句柄。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomSnapshot {
    /// 配置中的原始房间号，用于删除正确的配置项。
    pub source: u64,
    /// 官方接口确认的规范房间号，未确认时可能仍为原始号。
    pub id: u64,
    pub name: String,
    pub title: String,
    /// 未查询成功时为 None；已知值沿用接口的直播状态编码。
    pub live: Option<u64>,
    pub connected: bool,
}
/// 后台发布给界面的快照和有界队列。
/// revision 跟踪一般更新，records_revision 只跟踪账本变化，避免日志触发记录重建。
#[derive(Default)]
pub struct View { pub records: Vec<crate::ledger::Record>, pub record_total: usize, pub notifications: VecDeque<crate::notification::Notice>, pub running: bool, pub account: String, pub rooms: Vec<RoomSnapshot>, pub logs: crate::logging::LogBuffer, pub revision: u64, pub records_revision: u64 }
pub fn local_time() -> String {
    // 直接读取 Windows 本地时间，使日志跟随系统时区及夏令时设置。
    unsafe {
        let mut time = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut time);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond)
    }
}
/// 返回 Unix 秒；系统时间早于纪元时退回零，供截止时间计算使用。
pub fn now() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() }
/// 只接受正整数房间号或官方直播间链接，不从任意文本中提取数字。
pub fn room_id(text: &str) -> Option<u64> {
    let text = text.trim();
    let value = if text.bytes().all(|x| x.is_ascii_digit()) { text } else {
        let url = text.strip_prefix("https://live.bilibili.com/").or_else(|| text.strip_prefix("http://live.bilibili.com/"))?;
        url.split(['?', '/', '#']).next()?
    };
    value.parse::<u64>().ok().filter(|x| *x > 0)
}
// 回归测试覆盖旧配置安全默认值、数值边界、房间输入和日志保留上限。
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn room_inputs() { assert_eq!(room_id("https://live.bilibili.com/123?x=1"),Some(123)); assert_eq!(room_id("0"),None); assert_eq!(room_id("https://evil.test/123"),None); }
    #[test] fn old_config_gets_safe_defaults() {
        let c:Config=serde_json::from_str(r#"{"rooms":[123],"poll_seconds":60}"#).unwrap();
        assert!(!c.auto_anchor && !c.auto_red && !c.auto_follow);
        assert_eq!(c.websocket_limit,16);assert_eq!(c.offline_poll_seconds,240);
        assert_eq!(c.min_remaining_seconds,0);assert!(c.exclude_keywords.is_empty());
        assert!(c.include_keywords.is_empty());assert!(!c.ignore_fans_club);
        assert!(c.log_discovery&&c.log_skipped&&c.log_room_events&&c.result_check_enabled);assert_eq!(c.result_check_seconds,30);
        assert!(c.log_auto_scroll);assert_eq!(c.ui_refresh_seconds,1);
        assert_eq!(c.request_gap_ms,1500);assert_eq!(c.history_display_limit,300);assert!(c.close_to_tray);
        let copy:Config=serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(copy.rooms,c.rooms);assert_eq!(copy.log_limit,300);
        assert!(copy.log_auto_scroll);assert_eq!(copy.ui_refresh_seconds,1);
        let changed=Config{log_auto_scroll:false,ui_refresh_seconds:10,..c};
        let copy:Config=serde_json::from_str(&serde_json::to_string(&changed).unwrap()).unwrap();
        assert!(!copy.log_auto_scroll);assert_eq!(copy.ui_refresh_seconds,10);
    }
    #[test] fn advanced_config_bounds() {
        let mut c=Config{websocket_limit:100,offline_poll_seconds:0,min_remaining_seconds:u64::MAX,log_limit:1,..Default::default()};
        c.validate().unwrap();assert_eq!(c.websocket_limit,16);assert_eq!(c.offline_poll_seconds,30);assert_eq!(c.min_remaining_seconds,3600);assert_eq!(c.log_limit,20);
        c.request_gap_ms=0;c.history_display_limit=0;c.validate().unwrap();assert_eq!(c.request_gap_ms,1500);assert_eq!(c.history_display_limit,20);
        c.request_gap_ms=u64::MAX;c.history_display_limit=u64::MAX;c.validate().unwrap();assert_eq!(c.request_gap_ms,10000);assert_eq!(c.history_display_limit,1000);
        c.request_gap_ms=4200;c.history_display_limit=450;c.validate().unwrap();assert_eq!(c.request_gap_ms,4200);assert_eq!(c.history_display_limit,450);
        c.ui_refresh_seconds=0;c.validate().unwrap();assert_eq!(c.ui_refresh_seconds,1);
        c.ui_refresh_seconds=u64::MAX;c.validate().unwrap();assert_eq!(c.ui_refresh_seconds,10);
        c.result_check_seconds=0;c.validate().unwrap();assert_eq!(c.result_check_seconds,10);
        c.result_check_seconds=u64::MAX;c.validate().unwrap();assert_eq!(c.result_check_seconds,3600);
        c.include_keywords="字".repeat(501);assert!(c.validate().is_err());c.include_keywords.clear();
        c.exclude_keywords="字".repeat(501);assert!(c.validate().is_err());
    }
    #[test] fn local_log_has_calendar_time_and_stays_bounded() {
        let mut v=View::default();v.configure_logs(Arc::new(Config{log_limit:20,..Default::default()}));for _ in 0..25{v.log("test");}
        assert_eq!(v.logs.len(),20);let s=&v.logs[0];assert_eq!(&s[5..6],"-");assert_eq!(&s[11..12]," ");assert_eq!(&s[14..15],":");assert!(s.ends_with("] test"));
    }
    #[test] fn config_bounds() { let mut c=Config {rooms:vec![1,1,2],poll_seconds:0,..Default::default()}; c.validate().unwrap(); assert_eq!(c.rooms,vec![1,2]); assert_eq!(c.poll_seconds,10); }
}
