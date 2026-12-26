//! 配置、房间展示快照及监控线程与界面共享的内存状态。
//!
//! 持久化配置不含 Cookie；账号凭据由存储模块单独加密保存。
//! 活动时间戳使用 Unix 秒，日志时间按 Windows 本地时区显示。请求间隔另以毫秒配置。
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// 跨线程共享视图。持锁期间只更新或复制内存数据，不在锁内等待网络请求。
pub type Shared = Arc<Mutex<View>>;

pub const MIN_REQUEST_GAP_MS: u64 = 100;
pub const MIN_MEDAL_REQUEST_GAP_MS: u64 = 100;
pub const DEFAULT_MEDAL_REQUEST_GAP_MS: u64 = 1_500;
pub const MAX_REQUEST_GAP_MS: u64 = 10_000;
pub const MIN_LIKE_GAP_MS: u64 = 100;
pub const DEFAULT_LIKE_GAP_MS: u64 = 5_000;
pub fn request_gap_ms(value: u64) -> u64 {
    value.clamp(MIN_REQUEST_GAP_MS, MAX_REQUEST_GAP_MS)
}
pub fn medal_request_gap_ms(value: u64) -> u64 {
    value.clamp(MIN_MEDAL_REQUEST_GAP_MS, MAX_REQUEST_GAP_MS)
}

pub const MIN_LOG_PAGE_SIZE: usize = 50;
pub const MAX_LOG_PAGE_SIZE: usize = 1_000;
pub const MIN_LOG_SPACE_MB: u64 = 50;
pub const MAX_LOG_SPACE_MB: u64 = 5_000;
pub const MIN_LOG_DETAIL_LIMIT: usize = 256;
pub const MAX_LOG_DETAIL_LIMIT: usize = 32_768;
pub const MIN_WINDOW_WIDTH: u64 = 960;
pub const MAX_WINDOW_WIDTH: u64 = 2_560;
pub const MIN_WINDOW_HEIGHT: u64 = 640;
pub const MAX_WINDOW_HEIGHT: u64 = 1_600;
pub const MIN_UI_FONT_SIZE: u64 = 12;
pub const MAX_UI_FONT_SIZE: u64 = 18;
pub const MIN_HISTORY_PAGE_SIZE: u64 = 20;
pub const MAX_HISTORY_PAGE_SIZE: u64 = 1_000;

/// 可持久化的用户配置。缺失字段采用默认值，以兼容旧版配置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 用户输入的房间号，可能包含短号；规范房间号在监控查询后确定。
    pub rooms: Vec<u64>,
    /// 开播提醒绑定原始房间号。校验时仅保留仍在监控列表中的条目。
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
    /// 随机等待窗口，零表示不额外等待。临近开奖时可提前进入资格核实。
    pub join_window_seconds: u64,
    pub urgent_join_seconds: u64,
    pub result_backoff: bool,
    /// 已开播房间的轮询间隔，单位为秒，并非所有房间完成一轮的时间保证。
    pub poll_seconds: u64,
    /// 监控队列中相邻 HTTP 请求的最小启动间隔，范围为 100–10000 毫秒。
    pub request_gap_ms: u64,
    /// 勋章队列独立计时，允许 100–10000 毫秒。旧配置缺少此项时默认 1500 毫秒。
    pub medal_request_gap_ms: u64,
    /// 同批点赞从上一笔返回到下一笔提交至少等待 100 毫秒。此项不受 HTTP 间隔上限约束。
    pub medal_like_gap_ms: u64,
    /// 历史页每页显示 20–1000 条，调整条数不影响账本工作集或防重依据。
    pub history_display_limit: u64,
    /// 0 表示不按天清理普通历史。清理时会一并移除相应记录的防重依据。
    pub history_retention_days: u64,
    pub close_to_tray: bool,
    /// 软件启动并恢复参与记录后是否自动开始监控。
    pub auto_start_monitor: bool,
    pub notifications_enabled: bool,
    pub notify_win: bool,
    pub notify_discovery: bool,
    pub discovery_kind: String,
    pub notify_stopped: bool,
    pub notification_sound: bool,
    pub notification_duration: String,
    pub notification_background_only: bool,
    // 自动写操作各自授权；旧配置缺失字段时均保持关闭。
    pub auto_anchor: bool,
    pub auto_red: bool,
    /// Automatic red participation allow/deny scope. Missing legacy fields use allow-all.
    #[serde(skip_serializing_if="crate::red_scope::Scope::is_default")]
    pub red_scope: crate::red_scope::Scope,
    pub auto_follow: bool,
    pub auto_unfollow: bool,
    /// 工作台内存中的日志条数上限，独立于历史日志分页和空间上限。
    pub log_limit: usize,
    pub log_persist: bool,
    pub log_restore: bool,
    pub log_page_size: usize,
    pub log_regular_days: u64,
    pub log_important_days: u64,
    pub log_network_days: u64,
    pub log_network_persist: bool,
    pub log_response_persist: bool,
    /// 仅控制按天清理，空间上限始终生效。
    pub log_auto_clean: bool,
    pub log_space_mb: u64,
    /// 仅控制 SQLite 参与状态和勋章任务的业务摘要，0 表示永久保留。
    pub db_log_retention_days: u64,
    // 日志筛选只影响后续一般日志，不影响监控结果、错误记录和系统通知。
    pub log_level: String,
    pub log_running: bool,
    pub log_monitor: bool,
    pub log_discovery: bool,
    pub log_join: bool,
    pub log_winners: bool,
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
    /// Whether captured response JSON replaces credential-like values, URLs, and sensitive fields.
    pub log_response_redact: bool,
    /// Whether request detail templates hide parameter values and sensitive fields.
    pub log_request_redact: bool,
    pub log_smart_retention: bool,
    pub log_merge_repeats: bool,
    pub log_detail_limit_enabled: bool,
    pub log_detail_limit: usize,
    pub log_auto_scroll: bool,
    /// 前台界面的刷新周期，单位为秒，独立于后台房间轮询周期。
    pub ui_refresh_seconds: u64,
    pub window_width: u64,
    pub window_height: u64,
    pub start_maximized: bool,
    /// 启动后仅保留托盘图标并隐藏主窗口；可从托盘恢复。
    pub start_to_tray: bool,
    /// 是否在当前 Windows 用户登录时启动本程序。
    pub start_with_windows: bool,
    /// 直播间打开方式：browser、pilinara 或 custom。
    pub room_open_mode: String,
    /// PiliNara 可留空自动查找；自定义程序保存完整可执行文件路径。
    pub room_open_program: String,
    pub ui_font_size: u64,
    pub compact_layout: bool,
    /// 记录网格的行、列间距，单位为逻辑像素。
    pub record_card_gap: u64,
    pub theme_mode: String,
    pub accent_color: String,
    /// 是否主动补查结果；关闭后仍接收弹幕证据并归档超过补查期限的记录。
    pub result_check_enabled: bool,
    /// 关闭递增退避时使用的固定补查周期，单位为秒。实际发送仍受请求限速约束。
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
        auto_start_monitor: true,
        auto_unfollow: false,
        medal_request_gap_ms: DEFAULT_MEDAL_REQUEST_GAP_MS,
        medal_like_gap_ms: DEFAULT_LIKE_GAP_MS,
        live_notice_rooms:vec![], notify_live:true, notify_joined:false, notify_failed:false, discovery_kind:"both".into(),
        notification_duration:"system".into(),
        red_poll_seconds:60, offline_red:false, result_backoff:true, red_scope:crate::red_scope::Scope::default(),
        idle_enabled:false, idle_after_seconds:600, idle_poll_seconds:240, join_window_seconds:0, urgent_join_seconds:30,
        log_limit: 500, log_persist: true, log_restore: true, log_page_size: 200,
        log_regular_days: 30, log_important_days: 90, log_network_days: 3,
        log_network_persist: false, log_response_persist: false, log_auto_clean: true, log_space_mb: 500,
        db_log_retention_days: 30, log_level: "all".into(), log_running: true, log_monitor: true,
        log_discovery: true, log_join: true, log_winners: true, log_skipped: true, log_ended: false,
        log_room_status: false, log_room_events: true, log_medal: true,
        log_requests: false, log_request_start: true, log_request_end: true, log_queue: false,
        log_network_poll: true, log_network_result: true, log_network_write: true,
        log_responses: false, log_response_summary: true, log_response_redact: true, log_request_redact: true, log_smart_retention: false,
        log_merge_repeats: true, log_detail_limit_enabled: true, log_detail_limit: 4000,
        log_auto_scroll: true, ui_refresh_seconds: 1, window_width: 1200, window_height: 820, start_maximized: false, start_to_tray: false, start_with_windows: false, room_open_mode: "browser".into(), room_open_program: String::new(), ui_font_size: 14, compact_layout: true, record_card_gap: 8, theme_mode: "system".into(), accent_color: "violet".into(), result_check_enabled: true, result_check_seconds: 30, websocket_limit: 16, offline_poll_seconds: 240, min_remaining_seconds: 0, exclude_keywords: String::new(), include_keywords: String::new(), ignore_fans_club: false, ignore_follow: false, ignore_medal: false, ignore_guard: false, ignore_level: false } }
}
impl Config {
    pub(crate) fn bounded_log_detail_limit(&self) -> usize {
        self.log_detail_limit.clamp(MIN_LOG_DETAIL_LIMIT, MAX_LOG_DETAIL_LIMIT)
    }

    /// 统一校验并规范化配置：房间排序去重，数值限制在范围内，非法枚举或长文本报错。
    /// 表单和导入的原生设置由 settings 先做严格检查。读取本地文件及转换旧脚本时允许修正数值。
    pub fn validate(&mut self) -> anyhow::Result<()> {
        // 房间上限按不同的原始号码计算，排序后的列表也用于筛掉已移除房间的开播提醒。
        self.rooms.sort_unstable(); self.rooms.dedup();
        self.live_notice_rooms.sort_unstable();self.live_notice_rooms.dedup();
        self.live_notice_rooms.retain(|id|self.rooms.binary_search(id).is_ok());
        anyhow::ensure!(["both","anchor","red"].contains(&self.discovery_kind.as_str()), "发现提醒类别无效");
        anyhow::ensure!(["system","short","long"].contains(&self.notification_duration.as_str()), "通知显示时长无效");
        self.red_poll_seconds=self.red_poll_seconds.max(10);
        self.idle_after_seconds=self.idle_after_seconds.max(60);
        self.idle_poll_seconds=self.idle_poll_seconds.max(30);
        self.urgent_join_seconds=self.urgent_join_seconds.max(5);
        anyhow::ensure!(self.rooms.iter().all(|x| *x > 0), "房间号必须大于0");
        anyhow::ensure!(self.rooms.len() <= 1000, "最多监控 1000 个不同房间，房间越多，状态查询和抽奖轮询排队越久");
        self.poll_seconds = self.poll_seconds.max(10);
        self.request_gap_ms = request_gap_ms(self.request_gap_ms);
        self.medal_request_gap_ms = medal_request_gap_ms(self.medal_request_gap_ms);
        self.medal_like_gap_ms = self.medal_like_gap_ms.max(MIN_LIKE_GAP_MS);
        self.history_display_limit = self.history_display_limit.clamp(MIN_HISTORY_PAGE_SIZE, MAX_HISTORY_PAGE_SIZE);
        self.log_limit = self.log_limit.clamp(crate::logging::MIN_LOG_LIMIT,crate::logging::MAX_LOG_LIMIT);
        self.log_page_size = self.log_page_size.clamp(MIN_LOG_PAGE_SIZE, MAX_LOG_PAGE_SIZE);
        self.log_network_days = self.log_network_days.max(1);
        self.log_space_mb = self.log_space_mb.clamp(MIN_LOG_SPACE_MB, MAX_LOG_SPACE_MB);
        self.log_detail_limit = self.bounded_log_detail_limit();
        anyhow::ensure!(["all","normal","important"].contains(&self.log_level.as_str()), "日志详细程度无效");
        self.ui_refresh_seconds = self.ui_refresh_seconds.max(1);
        self.window_width = self.window_width.clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_WIDTH);
        self.window_height = self.window_height.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_HEIGHT);
        self.ui_font_size = self.ui_font_size.clamp(MIN_UI_FONT_SIZE, MAX_UI_FONT_SIZE);
        self.record_card_gap = self.record_card_gap.min(24);
        anyhow::ensure!(crate::settings::THEME_OPTIONS.iter().any(|&(mode, _)| mode == self.theme_mode), "主题模式无效");
        crate::settings::validate_accent(&self.accent_color)?;
        let program = self.room_open_program.trim().trim_matches('"').to_string();
        self.room_open_program = program;
        let mode = crate::room_open::RoomOpenMode::parse(&self.room_open_mode)
            .ok_or_else(|| anyhow::anyhow!("直播间打开方式无效"))?;
        anyhow::ensure!(self.room_open_program.chars().count() <= 1024, "播放器程序路径最多1024字");
        if mode == crate::room_open::RoomOpenMode::Custom {
            anyhow::ensure!(!self.room_open_program.is_empty(), "自定义程序打开方式需要选择程序路径");
        }
        // 浏览器模式允许保留旧播放器路径，即使程序已被移走也能保存其他设置。
        if !self.room_open_program.is_empty() && mode != crate::room_open::RoomOpenMode::Browser {
            crate::room_open::validate_program_path(&self.room_open_program)?;
        }
        self.websocket_limit = self.websocket_limit.min(16);
        self.offline_poll_seconds = self.offline_poll_seconds.max(30);
        self.result_check_seconds = self.result_check_seconds.max(10);
        anyhow::ensure!(self.exclude_keywords.chars().count() <= 500, "排除关键词最多500字");
        anyhow::ensure!(self.include_keywords.chars().count() <= 500, "仅参与关键词最多500字");
        self.red_scope.validate()?;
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
    /// 本轮监控确认的主播 UID；缓存资料和待查询房间为 0。
    pub anchor: u64,
    pub name: String,
    pub title: String,
    /// B站房间接口返回的当前场次开播时间；不是本机发现直播的时间。
    pub live_time: Option<String>,
    /// 未查询成功时为 None；已知值沿用接口的直播状态编码。
    pub live: Option<u64>,
    pub connected: bool,
}

/// 每位主播最近一次开播和最近一次下播的本机观测时间（Unix 秒）；不是完整场次历史，也非服务端精确时间。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamTimes {
    pub last_live: Option<u64>,
    pub last_offline: Option<u64>,
}
impl StreamTimes {
    pub(crate) fn merge(&mut self, other: Self) {
        self.last_live = self.last_live.max(other.last_live);
        self.last_offline = self.last_offline.max(other.last_offline);
    }

    /// 首次、未知、重复及轮播/未开播互转均不补造事件。
    pub(crate) fn transition(previous: Option<u64>, live: Option<u64>) -> Option<bool> {
        match (previous, live) {
            (Some(0 | 2), Some(1)) => Some(true),
            (Some(1), Some(0 | 2)) => Some(false),
            _ => None,
        }
    }

    /// 更新最近观测。调用者先核实身份和房间。
    pub(crate) fn observe(&mut self, previous: Option<u64>, live: Option<u64>, at: u64) -> bool {
        if at == 0 { return false; }
        let slot = match Self::transition(previous, live) {
            Some(true) => &mut self.last_live,
            Some(false) => &mut self.last_offline,
            None => return false,
        };
        let next = Some(at).max(*slot);
        let changed = next != *slot;
        *slot = next;
        changed
    }
}

/// 本机实际观测到的状态转换，非平台场次时间。seq 用于同秒事件的稳定排序。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamEvent {
    pub seq: i64,
    pub anchor: u64,
    pub room: u64,
    pub live: bool,
    pub observed_at: u64,
}

pub fn host_name(name: &str) -> &str {
    match name.trim() {
        "" => "未知主播",
        name => name,
    }
}

pub fn host_label(name: &str) -> String {
    match host_name(name) {
        "未知主播" => "未知主播".to_owned(),
        name => format!("主播 {name}"),
    }
}

impl View {
    /// 优先匹配规范号，再按原始号查找。房间快照没有昵称时，取该房间最近更新的非空记录名。
    /// 整个查找只使用内存中的数据，日志渲染不会触发网络查询。
    pub fn room_host(&self, room: u64) -> &str {
        self.rooms.iter().find(|r| r.id == room && !r.name.trim().is_empty())
            .or_else(|| self.rooms.iter().find(|r| r.source == room && !r.name.trim().is_empty()))
            .map(|r| r.name.trim())
            .or_else(|| self.records.iter().filter(|r| r.room == room && !r.info.host.trim().is_empty())
                .max_by_key(|r| r.updated).map(|r| r.info.host.trim()))
            .unwrap_or("未知主播")
    }
}
/// 按原始房间号展示；同一规范房间的别名共享连接计数。时间均为本机 Unix 秒。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RoomConnection {
    pub id: u64,
    pub state: &'static str,
    pub disconnects: u64,
    pub failures: u64,
    pub last_message: Option<u64>,
    pub last_heartbeat: Option<u64>,
    pub last_open: Option<u64>,
    pub retry_at: Option<u64>,
}

/// 仅保留本轮监控的内存统计；累计量按连接事件计数，不对房间别名重复求和。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnectionHealth {
    pub account_generation: u64,
    pub network: Option<bool>,
    pub blocked: Option<&'static str>,
    pub connected: usize,
    pub disconnects: u64,
    pub failures: u64,
    pub recoveries: u64,
    pub last_check: Option<(u64, &'static str)>,
    pub rooms: std::collections::HashMap<u64, RoomConnection>,
}

/// 后台发布给界面的快照和有界队列。
/// records 仅保存内存工作集，record_total 还包括移出内存的旧记录。计算历史总数时不能只取向量长度。
/// revision 标识一般更新。房间和账本各有独立版本号，界面可复用未变的列表。
#[derive(Default)]
pub struct View { pub records: Vec<crate::ledger::Record>, pub record_total: usize, pub notifications: VecDeque<crate::notification::Notice>, pub account_generation: u64, pub running: bool, pub account: String, pub rooms: Vec<RoomSnapshot>, pub rooms_revision: u64, pub logs: crate::logging::LogBuffer, pub revision: u64, pub records_revision: u64,
    pub connections: ConnectionHealth, pub connections_revision: u64,
}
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
/// Unix 秒按本机时区格式化；0 或不可表示的时间留空。
pub fn local_timestamp(seconds: Option<u64>) -> String {
    let Some(seconds) = seconds.filter(|&seconds| seconds > 0) else { return String::new(); };
    let Ok(timestamp) = jiff::Timestamp::from_second(seconds.min(i64::MAX as u64) as i64) else { return String::new(); };
    jiff::tz::TimeZone::try_system().ok().map(|zone| zone.to_datetime(timestamp).strftime("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}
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
        assert_eq!(copy.rooms,c.rooms);assert_eq!(copy.log_limit,500);
        assert!(copy.log_persist && copy.log_restore && copy.log_auto_clean && !copy.log_network_persist);
        assert_eq!((copy.log_page_size, copy.log_space_mb), (200, 500));
        assert_eq!((copy.log_regular_days, copy.log_important_days, copy.log_network_days), (30, 90, 3));
        assert!(copy.log_auto_scroll);assert_eq!(copy.ui_refresh_seconds,1);
        let changed=Config{log_auto_scroll:false,ui_refresh_seconds:10,..c};
        let copy:Config=serde_json::from_str(&serde_json::to_string(&changed).unwrap()).unwrap();
        assert!(!copy.log_auto_scroll);assert_eq!(copy.ui_refresh_seconds,10);
    }
    #[test] fn advanced_config_bounds() {
        let mut c=Config{websocket_limit:100,offline_poll_seconds:0,min_remaining_seconds:u64::MAX,log_limit:1,..Default::default()};
        c.validate().unwrap();assert_eq!(c.websocket_limit,16);assert_eq!(c.offline_poll_seconds,30);assert_eq!(c.min_remaining_seconds,u64::MAX);assert_eq!(c.log_limit,20);
        c.request_gap_ms=99;c.medal_request_gap_ms=99;c.medal_like_gap_ms=99;c.history_display_limit=0;c.validate().unwrap();assert_eq!((c.request_gap_ms,c.medal_request_gap_ms,c.medal_like_gap_ms),(100,100,100));assert_eq!(c.history_display_limit,20);
        c.request_gap_ms=100;c.medal_request_gap_ms=100;c.medal_like_gap_ms=100;c.validate().unwrap();assert_eq!((c.request_gap_ms,c.medal_request_gap_ms,c.medal_like_gap_ms),(100,100,100));
        c.request_gap_ms=u64::MAX;c.medal_request_gap_ms=u64::MAX;c.medal_like_gap_ms=u64::MAX;c.history_display_limit=u64::MAX;c.validate().unwrap();assert_eq!((c.request_gap_ms,c.medal_request_gap_ms),(10000,10000));assert_eq!(c.medal_like_gap_ms,u64::MAX);assert_eq!(c.history_display_limit,1000);
        c.request_gap_ms=4200;c.history_display_limit=450;c.validate().unwrap();assert_eq!(c.request_gap_ms,4200);assert_eq!(c.history_display_limit,450);
        c.ui_refresh_seconds=0;c.validate().unwrap();assert_eq!(c.ui_refresh_seconds,1);
        c.ui_refresh_seconds=u64::MAX;c.validate().unwrap();assert_eq!(c.ui_refresh_seconds,u64::MAX);
        c.result_check_seconds=0;c.validate().unwrap();assert_eq!(c.result_check_seconds,10);
        c.result_check_seconds=u64::MAX;c.validate().unwrap();assert_eq!(c.result_check_seconds,u64::MAX);
        c.include_keywords="字".repeat(501);assert!(c.validate().is_err());c.include_keywords.clear();
        c.exclude_keywords="字".repeat(501);assert!(c.validate().is_err());
    }
    #[test] fn request_gap_helpers_keep_100_ms_floor_and_existing_ceiling() {
        for normalize in [request_gap_ms, medal_request_gap_ms] {
            assert_eq!(normalize(99), 100);
            assert_eq!(normalize(100), 100);
            assert_eq!(normalize(10_001), 10_000);
        }
    }
    #[test] fn interval_defaults_are_unchanged() {
        let config = Config::default();
        assert_eq!((config.request_gap_ms, config.medal_request_gap_ms, config.medal_like_gap_ms), (1500, 1500, 5000));
    }
    #[test] fn local_log_has_calendar_time_and_stays_bounded() {
        let mut v=View::default();v.configure_logs(Arc::new(Config{log_limit:20,..Default::default()}));for _ in 0..25{v.log("test");}
        assert_eq!(v.logs.len(),20);let s=&v.logs[0];assert_eq!(&s[5..6],"-");assert_eq!(&s[11..12]," ");assert_eq!(&s[14..15],":");assert!(s.ends_with("] test"));
    }
    #[test] fn config_bounds() { let mut c=Config {rooms:vec![1,1,2],poll_seconds:0,..Default::default()}; c.validate().unwrap(); assert_eq!(c.rooms,vec![1,2]); assert_eq!(c.poll_seconds,10); }
    #[test] fn start_to_tray_defaults_off_and_roundtrips() {
        assert!(!Config::default().start_to_tray);
        let old: Config = serde_json::from_str(r#"{"rooms":[123]}"#).unwrap();
        assert!(!old.start_to_tray);
        let changed = Config { start_to_tray: true, ..old };
        let saved: Config = serde_json::from_str(&serde_json::to_string(&changed).unwrap()).unwrap();
        assert!(saved.start_to_tray);
        assert!(!saved.start_maximized && !saved.start_with_windows);
    }
}
