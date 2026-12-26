//! GPUI 主窗口的状态与交互协调。
//!
//! 界面线程管理配置草稿、导航、托盘和展示快照；抽奖、勋章及头像网络工作由后台执行。
//! 隐藏或最小化只挂起展示资源，不停止监控；退出则等待后台安全结束后关闭事件循环。
use crate::{
    account::Account,
    engine::Runner,
    logging::{LogEntry, LogEvent},
    lottery_display::{PendingFilter, RecordPage, RecordPanels, RecordRow},
    model::{room_id, Config, RoomSnapshot, Shared, View},
    settings::{self, SettingKind},
    store,
    ui_layout::{Preferences, ViewMode},
};
use anyhow::{ensure, Context as _, Result};
use gpui_kit::{
    component::{
        button::{Button, ButtonVariants},
        color_picker::{ColorPickerEvent, ColorPickerState, ColorSelect},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        scroll::ScrollbarMode,
        switch::Switch,
        ActiveTheme, Colorize as _, Disableable, Icon, Sizable, Theme, ThemeMode, TitleBar,
        WindowExt as _,
    },
    prelude::*,
    *,
};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[path = "ui_login.rs"]
mod account_ui;
#[path = "ui_analytics.rs"]
mod analytics;
#[path = "ui_automation.rs"]
mod automation;
#[path = "ui_connections.rs"]
mod connections;
#[path = "ui_data.rs"]
mod data;
#[path = "ui_data_reads.rs"]
mod data_reads;
#[path = "ui_desktop.rs"]
mod desktop;
#[path = "ui_feature_host.rs"]
mod feature_host;
#[path = "ui_insights.rs"]
mod insights;
#[path = "ui_maintenance.rs"]
mod maintenance;
#[path = "ui_native.rs"]
mod native;
#[path = "ui_performance.rs"]
mod performance;
#[path = "ui_preview.rs"]
mod preview;
#[path = "ui_prizes.rs"]
mod prizes;
#[path = "ui_profiles.rs"]
mod profiles;
#[path = "ui_recovery.rs"]
mod recovery;
#[path = "ui_resources.rs"]
mod resources;
#[path = "ui_room_batch.rs"]
mod room_batch;
#[path = "ui_search.rs"]
mod search;
#[path = "ui_system.rs"]
mod system;
#[path = "tray.rs"]
mod tray;
#[path = "ui_view.rs"]
mod view;
use native::NativeWindow;

// GPUI can deliver a click even when a text drag ends inside the same hitbox.
// Keep keyboard activation independent of an unrelated existing selection.
pub(crate) fn detail_click(event: &ClickEvent, window: &mut Window, cx: &mut App) -> bool {
    match event {
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(tap) => !tap.long_press && tap.tap_count == 1,
        ClickEvent::Mouse(mouse) => {
            let delta = mouse.up.position - mouse.down.position;
            mouse.down.button == MouseButton::Left
                && mouse.down.click_count <= 1
                && !mouse.down.modifiers.shift
                && !mouse.up.modifiers.shift
                && delta.x.abs() < px(4.)
                && delta.y.abs() < px(4.)
                && !gpui_kit::base::TextSelection::has_selection(window, cx)
        }
    }
}

pub(crate) fn detail_key(event: &KeyDownEvent, window: &mut Window, cx: &mut App) -> bool {
    let key = &event.keystroke;
    if key.modifiers != Modifiers::default() || !matches!(key.key.as_str(), "enter" | "space") {
        return false;
    }
    cx.stop_propagation();
    window.prevent_default();
    !event.is_held
}

/// 只在工作区和详情行之间跟随鼠标，不把输入框、复选框或行内按钮的焦点抢走。
#[derive(Clone, Default)]
pub(crate) struct DetailFocus {
    workspace: Option<FocusHandle>,
    current: Rc<RefCell<Option<WeakFocusHandle>>>,
}

impl DetailFocus {
    pub(crate) fn row(&self, item: Stateful<Div>, window: &mut Window, cx: &App) -> Stateful<Div> {
        let focus = self.handle(&item, window, cx);
        self.follow(item.track_focus(&focus), focus)
    }

    fn handle(&self, item: &Stateful<Div>, window: &mut Window, cx: &App) -> FocusHandle {
        // 让焦点和虚拟列表中实际绘制的元素同寿命，不缓存下标或上次打开的内容。
        let id = Element::id(item).expect("详情行需要稳定的元素 ID");
        let focus = window.with_global_id(id, |id, window| {
            window.with_element_state(id, |previous: Option<FocusHandle>, _| {
                let handle = previous.unwrap_or_else(|| cx.focus_handle().tab_stop(true));
                (handle.clone(), handle)
            })
        });
        if focus.is_focused(window) {
            self.current.replace(Some(focus.downgrade()));
        }
        focus
    }

    fn follow(&self, item: Stateful<Div>, focus: FocusHandle) -> Stateful<Div> {
        let group = self.clone();
        item.on_hover(move |over, window, cx| {
            if !*over || window.last_input_was_keyboard() || !focus.is_rendered(window)
                || window.has_active_dialog(cx)
            {
                return;
            }
            // 切页后旧输入框的实体可能保留，但它不再接收本页的输入。
            let can_follow = window.focused(cx).as_ref().is_none_or(|handle| {
                !handle.is_rendered(window)
                    || group.workspace.as_ref() == Some(handle)
                    || group.current.borrow().as_ref().is_some_and(|row| row == handle)
            });
            if can_follow {
                group.current.replace(Some(focus.downgrade()));
                focus.focus(window, cx);
            }
        })
    }
}

// 在途可选资源（开播资料/头像、奖品图片）并发上限。槽位占满时带图提醒暂缓出队，
// 其余提醒照常派发；可选资源永远不是通知的必经前置条件。
const RESOURCE_SLOTS: u8 = 4;

fn history_pages(total: usize, limit: usize) -> usize {
    total.div_ceil(limit.clamp(1, crate::model::MAX_HISTORY_PAGE_SIZE as usize))
}

// 直接使用已完成的结果；慢读才通知界面。计时器与本次读取同寿命，不会串到下一次翻页。
async fn await_page<T: 'static>(
    task: Task<T>,
    has_page: bool,
    cx: &mut AsyncApp,
    on_slow: impl FnOnce(&mut AsyncApp),
) -> T {
    use futures_util::future::{select, Either};
    if !has_page {
        return task.await;
    }
    let timer = cx.background_executor().timer(Duration::from_millis(200));
    match select(std::pin::pin!(task), std::pin::pin!(timer)).await {
        Either::Left((result, _)) => result,
        Either::Right((_, task)) => {
            on_slow(cx);
            task.await
        }
    }
}

// 移除后再添加的房间号可能相同。按 Rc 实例识别请求，防止旧回调清空新任务或发出过期提醒。
fn finish_live_request(pending: &mut Vec<Rc<u64>>, request: &Rc<u64>) -> bool {
    let Some(index) = pending
        .iter()
        .position(|current| Rc::ptr_eq(current, request))
    else {
        return false;
    };
    pending.remove(index);
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccountTab {
    Login,
    Config,
    Backup,
    WebDav,
    Sync,
    Restore,
    Json,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum DisplaySection {
    #[default]
    Appearance,
    Window,
    Startup,
    Player,
    History,
}

impl DisplaySection {
    const TABS: [(Self, &'static str); 5] = [
        (Self::Appearance, "外观与排版"),
        (Self::Window, "窗口尺寸"),
        (Self::Startup, "启动与托盘"),
        (Self::Player, "直播间打开方式"),
        (Self::History, "刷新与历史"),
    ];

    fn for_key(key: &str) -> Self {
        match key {
            "window_width" | "window_height" | "start_maximized" => Self::Window,
            "start_with_windows" | "start_to_tray" | "auto_start_monitor" | "close_to_tray" => {
                Self::Startup
            }
            "room_open_mode" | "room_open_program" => Self::Player,
            "ui_refresh_seconds" | "history_display_limit" | "history_retention_days" => {
                Self::History
            }
            _ => Self::Appearance,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Dashboard,
    Pending,
    Active,
    Ended,
    History,
    Medals,
    Account,
    Settings,
    LogCenter,
    LogArchive,
    LogNetwork,
    Tools,
}
impl Page {
    fn shows_live_logs(self) -> bool {
        matches!(self, Self::Dashboard | Self::LogCenter | Self::LogNetwork)
    }

    fn title(self) -> &'static str {
        match self {
            Self::Dashboard => "监控工作台",
            Self::Pending => "待参与",
            Self::Active => "正在参与",
            Self::Ended => "已结束",
            Self::History => "全部记录",
            Self::Medals => "勋章墙",
            Self::Account => "账号与数据",
            Self::Settings => "偏好设置",
            Self::Tools => "运行工具",
            Self::LogCenter | Self::LogArchive | Self::LogNetwork => "日志中心",
        }
    }
}
/// 与 SETTINGS 顺序对应的表单草稿，输入实体在切页及窗口隐藏时保留。
enum SettingEditor {
    Bool(bool),
    Choice(String),
    Number(Entity<InputState>),
    Text(Entity<TextareaState>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum FeedbackKind {
    Info,
    Warning,
    Error,
    Waiting,
}

struct Feedback {
    message: String,
    kind: FeedbackKind,
    deadline: Option<Instant>,
    target: Option<crate::notification::Target>,
}
impl Feedback {
    fn new(kind: FeedbackKind, message: impl Into<String>, now: Instant) -> Self {
        let seconds = match kind {
            FeedbackKind::Info => Some(4),
            FeedbackKind::Warning => Some(8),
            FeedbackKind::Error => Some(12),
            FeedbackKind::Waiting => None,
        };
        Self {
            message: message.into(),
            kind,
            deadline: seconds.map(|s| now + Duration::from_secs(s)),
            target: None,
        }
    }

    fn is_error(&self) -> bool {
        matches!(self.kind, FeedbackKind::Warning | FeedbackKind::Error)
    }
}

#[derive(Default)]
struct Footer {
    current: Option<Feedback>,
    hovered_since: Option<Instant>,
    last_warning: Option<(Arc<str>, Instant)>,
}

impl Footer {
    fn show(&mut self, kind: FeedbackKind, message: impl Into<String>, now: Instant) {
        self.current = Some(Feedback::new(kind, message, now));
        if self.hovered_since.is_some() {
            self.hovered_since = Some(now);
        }
    }

    fn show_notice(&mut self, notice: &crate::notification::Notice, now: Instant) {
        use crate::notification::Kind;
        let kind = match notice.kind {
            Kind::Stopped(_) | Kind::Failed(_) | Kind::Verification(_) | Kind::LoginExpired => {
                FeedbackKind::Warning
            }
            _ => FeedbackKind::Info,
        };
        let mut message = notice.title.clone();
        if !notice.body.trim().is_empty() {
            message.push_str(" · ");
            message.push_str(notice.body.trim());
        }
        let mut feedback = Feedback::new(kind, message, now);
        feedback.target = Some(notice.kind.target());
        feedback.deadline = Some(now + Duration::from_secs(8));
        self.current = Some(feedback);
    }

    // 移出时才把悬停时长补回显示期限。悬停期间若换了提示，show 会重置计时起点。
    fn hover(&mut self, hovered: bool, now: Instant) {
        if hovered {
            self.hovered_since.get_or_insert(now);
        } else if let Some(start) = self.hovered_since.take() {
            if let Some(deadline) = self.current.as_mut().and_then(|f| f.deadline.as_mut()) {
                *deadline += now.duration_since(start);
            }
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        self.last_warning.take_if(|(_, until)| now >= *until);
        self.hovered_since.is_none()
            && self
                .current
                .take_if(|f| f.deadline.is_some_and(|end| now >= end))
                .is_some()
    }

    // 阅读中、操作失败或等待安全停止时，最新警告留在日志缓冲区，避免抢占提示。
    fn accepts_warning(&self) -> bool {
        self.hovered_since.is_none()
            && !self.current.as_ref().is_some_and(|f| {
                f.target.is_some() || matches!(f.kind, FeedbackKind::Error | FeedbackKind::Waiting)
            })
    }

    fn warn(&mut self, warning: crate::logging::LogWarning, now: Instant) -> bool {
        let crate::logging::LogWarning { id, line } = warning;
        let (time, body) = data::log_fields(&line);
        // 只与最近一次展示的警告正文比较。连续重复不延长一分钟的冷却，另一条警告会替换比较对象。
        if self
            .last_warning
            .as_ref()
            .is_some_and(|(last, until)| now < *until && data::log_fields(last).1 == body)
        {
            return false;
        }
        let clock = time.rsplit(' ').next().unwrap_or(time);
        let mut feedback =
            Feedback::new(FeedbackKind::Warning, format!("警告  {clock}  {body}"), now);
        feedback.target = id.map(crate::notification::Target::Log);
        self.current = Some(feedback);
        self.last_warning = Some((line, now + Duration::from_secs(60)));
        true
    }
}
/// 短暂切换窗口时无需回收热页。一次连续挂起只提交一次请求，恢复后取消待执行的请求。
#[derive(Default)]
struct IdleReclaim(Option<Instant>);
impl IdleReclaim {
    fn visibility_changed(&mut self, suspended: bool, now: Instant) {
        self.0 = suspended.then(|| now + Duration::from_secs(2));
    }

    fn take_due(&mut self, now: Instant) -> bool {
        self.0.take_if(|deadline| now >= *deadline).is_some()
    }
}

/// 写入失败后保留最新偏好。连续输入不会重置退避，退出补写则无需等待。
#[derive(Default)]
struct PreferenceWrite {
    dirty: bool,
    retry_at: Option<Instant>,
    delay: Duration,
}

impl PreferenceWrite {
    fn flush(
        &mut self,
        now: Instant,
        exiting: bool,
        save: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if !self.dirty || (!exiting && self.retry_at.is_some_and(|at| now < at)) {
            return Ok(());
        }
        if let Err(error) = save() {
            self.delay = (self.delay * 2).clamp(Duration::from_secs(5), Duration::from_secs(60));
            self.retry_at = Some(now + self.delay);
            return Err(error);
        }
        *self = Self::default();
        Ok(())
    }
}

/// 记录首条可见日志以及已读过的行内高度。智能裁剪可删除中间任意一条日志。
struct LogPosition {
    at_bottom: bool,
    anchor: Option<u64>,
    offset: Pixels,
}
impl LogPosition {
    fn capture(scroll: &ListState, rows: &[LogEntry]) -> Self {
        let top = scroll.logical_scroll_top();
        Self {
            at_bottom: rows.is_empty()
                || scroll.scroll_px_offset_for_scrollbar().y
                    <= -scroll.max_offset_for_scrollbar().y + px(4.),
            anchor: rows.get(top.item_ix).map(|row| row.id),
            offset: top.offset_in_item,
        }
    }

    fn restore(self, scroll: &ListState, rows: &[LogEntry], auto_scroll: bool, config: &Config) {
        // 为屏外行提供高度估计，GPUI 只测量视口附近的多行正文。
        scroll.reset_with_uniform_height(rows.len(), log_row_height(config));
        if rows.is_empty() {
            return;
        }
        if self.at_bottom && auto_scroll {
            scroll.scroll_to_end();
        } else if let Some(id) = self.anchor {
            // 裁剪后行号会变化。原日志仍在才复用行内偏移，否则从下一条的开头读起，末尾则取最后一条。
            let index = rows.partition_point(|row| row.id < id).min(rows.len() - 1);
            scroll.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: if rows[index].id == id {
                    self.offset
                } else {
                    px(0.)
                },
            });
        }
    }
}

fn log_row_height(config: &Config) -> Pixels {
    px(if config.compact_layout { 34. } else { 46. })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DashboardPanel {
    Rooms,
    Logs,
}

impl DashboardPanel {
    fn shortcut(key: &str, mods: Modifiers, current: Option<Self>) -> Option<Self> {
        if key == "escape" && mods == Modifiers::default() {
            return current;
        }
        if key != "enter" || !mods.control || !mods.alt || mods.platform {
            return None;
        }
        Some(if mods.shift { Self::Rooms } else { Self::Logs })
    }
}

/// 记录恢复期间仍可从托盘暂停。取消自动启动后，退出流程仍须等待恢复完成。
#[derive(Clone, Copy, PartialEq, Eq)]
enum LedgerRestore {
    AutoStart,
    StayPaused,
    Done,
}
impl LedgerRestore {
    fn new(preview: bool, config: &Config) -> Self {
        if preview {
            Self::Done
        } else if !config.auto_start_monitor || config.rooms.is_empty() {
            Self::StayPaused
        } else {
            Self::AutoStart
        }
    }

    fn pending(self) -> bool {
        self != Self::Done
    }

    fn cancel_auto_start(&mut self) {
        if self.pending() {
            *self = Self::StayPaused;
        }
    }

    fn finish(&mut self, success: bool) -> bool {
        std::mem::replace(self, Self::Done) == Self::AutoStart && success
    }
}

#[derive(Default)]
enum DailyBackup {
    #[default]
    Pending,
    Working,
    Done {
        day: jiff::civil::Date,
        created: bool,
        check_at: Instant,
    },
    Failed {
        retry_at: Instant,
    },
}

#[derive(Default)]
struct RestoreDialogState {
    id: String,
    preview_generation: u64,
    preview: Option<crate::database::backups::RestoreBackup>,
    previewing: bool,
    waiting: bool,
    applying: bool,
    done: bool,
    error: Option<String>,
}

/// 数据目录占用/互斥闸门的只读快照。所有“谁占用数据目录、恢复与备份入口能否进入”
/// 的判断集中在这里，不另存第二份忙碌标志，也不改变各操作原有的等待或提示语义。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DataDirectoryGate {
    runner: bool,
    medal: bool,
    history_read: bool,
    active_reads: usize,
    history_export: bool,
    log_center: bool,
    claim_save: bool,
    backup: bool,
    restore_pending: bool,
    restore_busy: bool,
}

impl DataDirectoryGate {
    /// 数据库替换前必须等待的后台占用者。恢复自身的 pending/busy 不在其中，
    /// 否则恢复会在等待自己时永远无法开始。
    fn blocks_restore(self) -> bool {
        self.runner
            || self.medal
            || self.history_read
            || self.active_reads > 0
            || self.history_export
            || self.log_center
            || self.claim_save
            || self.backup
    }

    /// 恢复记录或数据库恢复/重新载入仍在进行；历史页与中奖跟进等读写入口据此暂停。
    fn restore_pending(self) -> bool {
        self.restore_pending
    }

    /// 备份与恢复入口（读取列表、预览、确认恢复）需要等待的恢复中状态。
    fn restore_pending_or_busy(self) -> bool {
        self.restore_pending || self.restore_busy
    }

    /// 读取备份列表只等待正在执行或重新载入的恢复；初始账本恢复期间列表仍可加载。
    fn restore_busy(self) -> bool {
        self.restore_busy
    }

    /// 每日自动备份开关和手动备份需要等待的占用：恢复中或已有备份在写。
    fn backup_controls_blocked(self) -> bool {
        self.restore_pending_or_busy() || self.backup
    }

    /// 退出前必须等待的占用者。只读历史查询不在此列，保持原 ready_to_exit 的等待范围。
    fn blocks_exit(self) -> bool {
        self.restore_pending
            || self.runner
            || self.medal
            || self.history_export
            || self.log_center
            || self.claim_save
            || self.backup
    }
}

/// 返回（配置来源号，规范房号）。无已配置来源时以规范号作为新增目标。
fn resolve_medal_room(
    medal: &crate::medal::Medal,
    recent: Option<crate::api::RoomRead>,
    configured: &[u64],
    rooms: &[crate::model::RoomSnapshot],
) -> Result<(u64, u64)> {
    let anchor = medal.anchor;
    let requested = medal.link_room();
    let conflict = "直播间主播身份已变化，请刷新勋章墙后重试";
    ensure!(
        anchor > 0 && recent.is_none_or(|read| read.anchor == anchor),
        "{conflict}"
    );
    let active = rooms
        .iter()
        .filter(|r| configured.binary_search(&r.source).is_ok());
    let confirmed = active
        .clone()
        .filter(|r| r.anchor == anchor)
        .min_by_key(|r| (r.source != requested, r.id != requested, r.id == 0));
    let canonical = confirmed
        .map(|r| r.id)
        .filter(|id| *id > 0)
        .or_else(|| recent.map(|r| r.room).filter(|id| *id > 0))
        .unwrap_or(requested);
    let matches = |id| id != 0 && (id == requested || id == canonical);
    let mut source = confirmed.map(|r| r.source);
    for row in active {
        if matches(row.id) || matches(row.source) {
            ensure!(row.anchor == 0 || row.anchor == anchor, "{conflict}");
            source.get_or_insert(row.source);
        }
    }
    Ok((
        source.unwrap_or_else(|| {
            if configured.contains(&requested) {
                requested
            } else {
                canonical
            }
        }),
        canonical,
    ))
}

/// 主窗口拥有的交互状态；shared 是后台真实状态，rooms/logs/panels 是可重建展示快照。
struct LotteryApp {
    config: Config,
    shared: Shared,
    runner: Option<Runner>,
    restore: LedgerRestore,
    recovered: Option<crate::ledger::Ledger>,
    restore_dialog: Rc<RefCell<RestoreDialogState>>,
    restore_busy: bool,
    restore_reloading: bool,
    restore_backups: Vec<crate::database::backups::RestoreBackup>,
    restore_list_busy: bool,
    restore_list_error: Option<String>,
    account_client: Rc<Account>,
    sign_in: Option<crate::login::Login>,
    health: account_ui::Health,
    medal_panel: Entity<crate::medal_panel::MedalPanel>,
    tray: Option<tray::Tray>,
    native: Option<NativeWindow>,
    ui_suspended: bool,
    idle_reclaim: IdleReclaim,
    suspended_focus: Option<FocusHandle>,
    page: Page,
    pending_filter: PendingFilter,
    ui_preferences: Preferences,
    preference_write: PreferenceWrite,
    setting_group: &'static str,
    setting_search: Entity<InputState>,
    changed_only: bool,
    custom_only: bool,
    log_section: &'static str,
    display_section: DisplaySection,
    history_tools_open: [bool; 2],
    editors: Vec<SettingEditor>,
    saved_fields: Vec<String>,
    accent_picker: Entity<ColorPickerState>,
    room_input: Entity<InputState>,
    removed_room: Option<(u64, bool, Instant)>,
    room_search: Entity<InputState>,
    room_batch_mode: bool,
    room_batch_selection: BTreeSet<u64>,
    history_search: Entity<InputState>,
    log_center: view::log_center::LogCenter,
    history_query: crate::database::Query,
    saved_history: [(
        crate::database::Query,
        String,
        crate::ui_scroll::LazyRows<crate::notification::RecordId>,
    ); 2],
    history_exporting: bool,
    history_result: crate::database::History,
    history_reader: crate::database::HistoryReader,
    data_reads: data_reads::Reads,
    history_clock: crate::lottery_display::HistoryClock,
    history_generation: u64,
    history_busy: bool,
    history_slow: bool,
    history_error: bool,
    backup_busy: bool,
    daily_backup: DailyBackup,
    webdav: view::webdav::WebDav,
    backup_sync: view::backup_sync::BackupSync,
    claim_saving: bool,
    cookie_input: Entity<InputState>,
    import_input: Entity<InputState>,
    json_input: Entity<TextareaState>,
    // 表单和高级 JSON 各自记录草稿状态，应用其中一份前必须处理另一份，避免相互覆盖。
    dirty: bool,
    json_dirty: bool,
    json_saving: bool,
    account_tab: AccountTab,
    footer: Footer,
    account: String,
    rooms: Vec<RoomSnapshot>,
    detail_focus: DetailFocus,
    room_rows_cache: Option<(bool, Rc<Vec<crate::room_filter::RoomRow>>)>,
    activity: Rc<crate::room_activity::ActivityIndex>,
    activity_revision: Option<(u64, u64, u64)>,
    activity_sort: u8,
    activity_second: u64,
    red_alert_state: view::red_alerts::AlertState,
    resources: resources::Resources,
    performance: performance::Performance,
    connections: connections::Connections,
    exit_summary: String,
    restore_summary: String,
    automation: automation::Automation,
    insights: insights::Insights,
    analytics: analytics::Analytics,
    prizes: prizes::Prizes,
    search: search::Search,
    profiles: profiles::Profiles,
    system: system::System,
    desktop: desktop::Desktop,
    maintenance: maintenance::Maintenance,
    tools_tab: usize,
    tools_scroll: ScrollHandle,
    sidebar_room_count: usize,
    logs: Vec<LogEntry>,
    log_following: bool,
    saved_log_position: Option<LogPosition>,
    panels: RecordPanels,
    log_scroll: ListState,
    expanded_panel: Option<DashboardPanel>,
    workspace_focus: FocusHandle,
    sidebar_scroll: ScrollHandle,
    empty_rooms_scroll: ScrollHandle,
    room_scroll: UniformListScrollHandle,
    record_scroll: crate::ui_scroll::LazyRows<crate::notification::RecordId>,
    settings_scroll: ScrollHandle,
    account_scroll: ScrollHandle,
    // 普通状态版本与账本版本分开，新增日志无需重新排序全部参与记录。
    last_rooms_revision: Option<(u64, bool)>,
    wall_rooms_revision: Option<u64>,
    medal_link_revision: (u64, u64),
    last_logs_revision: Option<(u64, u64)>,
    last_records_revision: u64,
    record_snapshot: Option<crate::lottery_display::RecordSnapshot>,
    last_record_page: Option<RecordPage>,
    // Unix 秒；除账本/页面变化外，只在影响倒计时或分组的时间边界重建记录展示。
    next_record_refresh: Option<u64>,
    last_refresh: Option<Instant>,
    inbox: view::inbox::Inbox,
    resume_at: Option<Instant>,
    started_at: Option<Instant>,
    timer_label: String,
    pending_live: Vec<Rc<u64>>,
    pending_medal_detail: Option<(u64, u64, u64)>,
    pending_medal_room_lookup: Option<(u64, u64, u64)>,
    medal_detail_generation: u64,
    resource_slots: u8,
    stopping: bool,
    exiting: bool,
    preview: bool,
    last_task_progress: Option<crate::notification::TaskProgress>,
    suppressed_terminal_task: Option<u64>,
    // 持有订阅和定时任务，保证它们与窗口实体同寿命；下划线不表示可删除。
    _subscriptions: Vec<Subscription>,
    _timer: Task<()>,
}

/// 正式启动恢复配置和历史，预览仅构造内存样例；异步建窗错误在事件循环返回后上抛。
pub fn run(location_changed: bool) -> Result<()> {
    let mut startup = system::Startup::new(Instant::now());
    let is_preview = std::env::args().any(|argument| argument == "--preview");
    let mut recovery = recovery::Recovery::begin(is_preview);
    let interrupted = recovery.interrupted() || location_changed;
    let exit_summary = if location_changed {
        "已切换数据目录，请核对账号和历史，防止重复参与。".to_owned()
    } else { recovery.status() };
    startup.mark("恢复与启动准备");
    let mut log_worker = None;
    let (config, shared, mut initial_feedback) = if is_preview {
        preview::sample()
    } else {
        let config = store::load()?;
        let shared = Arc::new(Mutex::new(View::default()));
        let initial = Arc::new(config.clone());
        shared.lock().unwrap().configure_logs(initial.clone());
        if let Err(e) = crate::medal_avatar::migrate_live_avatars(&store::dir()) {
            shared
                .lock()
                .unwrap()
                .log(format!("迁移开播头像缓存失败：{e:#}"));
        }
        match crate::log_archive::Worker::start(store::dir(), &shared, initial) {
            Ok(worker) => log_worker = Some(worker),
            Err(error) => shared
                .lock()
                .unwrap()
                .log(format!("运行日志仅保留在内存，无法启动日志线程：{error}")),
        }
        (config, shared, None)
    };
    startup.mark("配置、缓存与日志");
    // 登录时按已保存开关对计划任务做收敛：关闭时也禁用已归属任务并清理自有旧 Run 项。
    // Run 项启动管理员程序会触发 UAC；真正登录启动由当前用户的最高权限交互任务执行。
    if !is_preview {
        if let Err(error) = crate::startup::apply(config.start_with_windows) {
            initial_feedback = Some(format!("同步 Windows 登录启动任务失败：{error:#}"));
        }
    }
    startup.mark("登录启动任务");
    if interrupted {
        let mut message = format!("{exit_summary} 本次启动保持暂停，请核对运行工具中的恢复摘要。");
        if let Some(previous) = initial_feedback.take() {
            message.push_str(&previous);
        }
        initial_feedback = Some(message);
    }
    // 预览默认不创建托盘，只有显式 --preview-tray 才用离线数据验证真实托盘生命周期。
    let tray = if is_preview && !std::env::args().any(|argument| argument == "--preview-tray") {
        None
    } else {
        Some(tray::Tray::new()?)
    };
    startup.mark("托盘准备");
    // 初始化/迁移失败时必须让用户看见错误，不可把它藏在托盘。
    let start_hidden =
        !is_preview && tray.is_some() && config.start_to_tray && initial_feedback.is_none();
    let startup_error = Rc::new(RefCell::new(None));
    let error_result = startup_error.clone();
    let exit_view = shared.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("zh-CN");
            Theme::change(theme_mode(&config, cx.window_appearance()), None, cx);
            apply_theme(&config, cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let display_size = cx.primary_display().map(|display| display.bounds().size);
            let bounds = Bounds::centered(None, window_size(&config, display_size), cx);
            // 小屏幕使用适配后的尺寸作为下限，避免常规最小宽高导致窗口超出屏幕。
            let minimum_size = size(
                bounds
                    .size
                    .width
                    .min(px(crate::model::MIN_WINDOW_WIDTH as f32)),
                bounds
                    .size
                    .height
                    .min(px(crate::model::MIN_WINDOW_HEIGHT as f32)),
            );
            let title = if is_preview {
                "B站直播抽奖助手 · 示例预览"
            } else {
                "B站直播抽奖助手"
            };
            let opened = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(if config.start_maximized {
                        WindowBounds::Maximized(bounds)
                    } else {
                        WindowBounds::Windowed(bounds)
                    }),
                    window_min_size: Some(minimum_size),
                    titlebar: Some(TitlebarOptions {
                        title: Some(title.into()),
                        ..TitleBar::title_bar_options()
                    }),
                    app_id: Some("BiliLotteryRust".into()),
                    show: !start_hidden,
                    focus: !start_hidden,
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        let mut ui = LotteryApp::new(
                            config,
                            shared,
                            tray,
                            is_preview,
                            initial_feedback,
                            window,
                            cx,
                        );
                        // 初始化回调尚未返回，异步账本结果和第一轮定时器均不能先于此处执行。
                        ui.exit_summary = exit_summary;
                        startup.mark("窗口与首份快照");
                        ui.system.startup = Some(startup);
                        if interrupted {
                            ui.restore.cancel_auto_start();
                            ui.automation.hold_current_window();
                        }
                        ui
                    })
                },
            );
            cx.spawn(async move |cx| {
                if let Err(error) = opened.await {
                    *startup_error.borrow_mut() = Some(format!("创建 GPUI 主窗口失败：{error:#}"));
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    if let Some(worker) = log_worker {
        exit_view
            .lock()
            .unwrap()
            .event(LogEvent::Monitor, "程序退出");
        drop(worker);
    }
    if let Some(error) = error_result.borrow_mut().take() {
        anyhow::bail!(error);
    }
    recovery.finish().context("清理运行标记失败")
}

fn theme_mode(config: &Config, appearance: WindowAppearance) -> ThemeMode {
    match config.theme_mode.as_str() {
        "dark" => ThemeMode::Dark,
        "light" => ThemeMode::Light,
        _ => appearance.into(),
    }
}

fn window_size(config: &Config, display: Option<Size<Pixels>>) -> Size<Pixels> {
    let (width, height) = data::fit_window(
        config.window_width as f32,
        config.window_height as f32,
        display.map(|size| (f32::from(size.width), f32::from(size.height))),
    );
    size(px(width), px(height))
}

// 选色器保留用户输入的原色，避免切换主题后把调整过的显示色写回配置。
fn picker_color(value: &str, dark: bool) -> Hsla {
    rgb(settings::custom_accent(value).unwrap_or_else(|| data::accent_colors(value, dark).0)).into()
}

/// 同步 GPUI Kit 的主题变量，使原生组件与自定义页面采用一致的字体和强调色。
fn apply_theme(config: &Config, cx: &mut App) {
    let dark = cx.theme().mode == ThemeMode::Dark;
    let (accent, hover, active, tint) = data::accent_colors(&config.accent_color, dark);
    Theme::update(cx, |theme| {
        theme.font_family = "Microsoft YaHei UI".into();
        theme.font_size = px(config.ui_font_size as f32);
        // 滚动或指向轨道时显示，闲置后淡出；无滚轮时也能直接找到并拖动滑块。
        theme.scrollbar_mode = ScrollbarMode::Hover;
        let colors = &mut theme.colors;
        let primary = rgb(accent).into();
        let hover = rgb(hover).into();
        let active = rgb(active).into();
        let foreground = rgb(if dark { 0x191429 } else { 0xffffff }).into();
        colors.primary = primary;
        colors.primary_hover = hover;
        colors.primary_active = active;
        colors.primary_foreground = foreground;
        colors.button_primary = primary;
        colors.button_primary_hover = hover;
        colors.button_primary_active = active;
        colors.button_primary_foreground = foreground;
        colors.ring = primary;
        colors.selection = rgb(tint).into();
        // 浮层、输入框和第三方控件也使用页面的表面色和文字色。
        let p = crate::ui_layout::Palette::for_mode(dark, primary, colors.selection);
        colors.background = p.panel;
        colors.foreground = p.ink;
        colors.popover = p.panel;
        colors.popover_foreground = p.ink;
        colors.border = p.line;
        colors.input = rgb(if dark { 0x51607b } else { 0xc3ccdc }).into();
        colors.muted = p.soft;
        colors.muted_foreground = p.muted;
        colors.button = p.panel;
        colors.button_foreground = p.ink;
        colors.button_hover = p.soft;
        colors.button_active = p.tint;
        colors.list_hover = p.soft;
        colors.list_active = p.tint;
        colors.list_active_border = primary;
        colors.accent = p.tint;
        colors.accent_foreground = p.accent;
    });
    crate::ui_scroll::apply_scrollbar_theme(cx);
}

impl LotteryApp {
    fn set_restore_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.restore_busy = busy;
        self.medal_panel
            .update(cx, |panel, _| panel.set_restore_busy(busy));
        cx.notify();
    }

    fn data_directory_gate(&self, cx: &App) -> DataDirectoryGate {
        DataDirectoryGate {
            runner: self.runner.is_some(),
            medal: self.medal_panel.read(cx).busy(),
            history_read: self.history_busy,
            active_reads: self.data_reads.active(),
            history_export: self.history_exporting,
            log_center: self.log_center.busy(),
            claim_save: self.claim_saving,
            backup: self.backup_busy
                || self.webdav.busy
                || (self.backup_sync.busy && !self.backup_sync.applying),
            restore_pending: self.restore.pending(),
            restore_busy: self.restore_busy,
        }
    }

    // 所有真实读库入口在修改 Loading/草稿前同步准入；展示 busy 清除不影响已发任务的租约。
    pub(super) fn begin_data_read(
        &self,
        cx: &App,
        additionally_blocked: bool,
    ) -> Option<data_reads::Lease> {
        let gate = self.data_directory_gate(cx);
        self.data_reads.try_acquire(
            self.preview || self.exiting || gate.restore_pending_or_busy() || additionally_blocked,
        )
    }

    fn new(
        config: Config,
        shared: Shared,
        tray: Option<tray::Tray>,
        is_preview: bool,
        initial_feedback: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let start_hidden =
            !is_preview && tray.is_some() && config.start_to_tray && initial_feedback.is_none();
        let (ui_preferences, initial_feedback) = if is_preview {
            (Preferences::default(), initial_feedback)
        } else {
            match Preferences::load(&store::dir()) {
                Ok(preferences) => (preferences, initial_feedback),
                Err(error) => (
                    Preferences::default(),
                    initial_feedback.or_else(|| Some(format!("{error:#}；已使用默认显示方式"))),
                ),
            }
        };
        let room_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入房间号或直播间链接"));
        let room_search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("房间号、主播、标题或 #配置号")
                .default_value(ui_preferences.room_search.clone())
        });
        let history_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("房间号、抽奖 ID、主播或奖品"));
        let cookie_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴 B 站 Cookie")
                .masked(true)
        });
        let import_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("选择配置 JSON 文件，也可以粘贴路径")
        });
        let json_input =
            cx.new(|cx| TextareaState::new(window, cx).default_value(config_json(&config)));
        let saved_fields: Vec<_> = settings::editor_values(&config).collect();
        let editors = Self::make_editors(&saved_fields, window, cx);
        let initial_color = picker_color(&config.accent_color, cx.theme().mode == ThemeMode::Dark);
        let accent_picker =
            cx.new(|cx| ColorPickerState::new(window, cx).default_value(initial_color));
        let mut subscriptions = vec![cx.subscribe_in(
            &accent_picker,
            window,
            |ui, picker, event: &ColorPickerEvent, window, cx| {
                let ColorPickerEvent::Change(Some(color)) = event else {
                    return;
                };
                if ui.exiting {
                    return;
                }
                let opaque = Hsla { a: 1., ..*color };
                if color.a != 1. {
                    picker.update(cx, |state, cx| state.set_value(opaque, window, cx));
                }
                ui.select_accent(opaque.to_hex(), cx);
            },
        )];
        let setting_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索所有设置  Ctrl+F"));
        let webdav = view::webdav::WebDav::new(is_preview, window, cx, &mut subscriptions);
        let backup_sync = view::backup_sync::BackupSync::new(is_preview, window, cx);
        subscriptions.push(cx.subscribe_in(
            &setting_search,
            window,
            |ui, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    ui.settings_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }
            },
        ));
        for editor in &editors {
            let subscription = match editor {
                SettingEditor::Bool(_) | SettingEditor::Choice(_) => continue,
                SettingEditor::Number(input) => {
                    cx.subscribe_in(input, window, |ui, _, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            ui.form_changed(cx);
                        }
                    })
                }
                SettingEditor::Text(input) => {
                    cx.subscribe_in(input, window, |ui, _, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            ui.form_changed(cx);
                        }
                    })
                }
            };
            subscriptions.push(subscription);
        }
        subscriptions.push(cx.subscribe_in(
            &room_input,
            window,
            |ui, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    ui.add_room(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &room_search,
            window,
            |ui, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    ui.room_filter_changed(cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &history_search,
            window,
            |ui, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::PressEnter { .. } => {
                        ui.search_history(ui.history_query.wins, window, cx)
                    }
                    // 清空已用关键词立即解除筛选。只删除未提交的草稿时保留当前页。
                    InputEvent::Change
                        if !ui.history_query.search.is_empty()
                            && ui.history_search.read(cx).value().trim().is_empty() =>
                    {
                        ui.search_history(ui.history_query.wins, window, cx);
                    }
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }
            },
        ));
        let log_center = view::log_center::LogCenter::new(window, cx, &mut subscriptions);
        subscriptions.push(cx.subscribe_in(
            &json_input,
            window,
            |ui, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    ui.json_dirty =
                        ui.json_input.read(cx).value().as_str() != config_json(&ui.config);
                    cx.notify();
                }
            },
        ));
        let weak = cx.weak_entity();
        // 拦截默认销毁：托盘模式先隐藏，否则进入异步安全退出，均由本应用决定关闭时机。
        window.on_window_should_close(cx, move |window, cx| {
            let _ = weak.update(cx, |ui, cx| {
                if ui.restore_busy {
                    return;
                } else if ui.config.close_to_tray && ui.tray.is_some() {
                    ui.hide(window, cx);
                } else {
                    ui.confirm_exit(window, cx);
                }
            });
            false
        });
        let weak = cx.weak_entity();
        subscriptions.push(window.observe_window_visibility(move |_, window, cx| {
            let _ = weak.update(cx, |ui, cx| ui.sync_visibility(window, cx));
        }));
        let executor = cx.background_executor().clone();
        let timer = cx.spawn_in(window, async move |weak, cx| loop {
            // 每秒处理托盘事件和退出收尾。可见页面的数据刷新另受 ui_refresh_seconds 控制。
            executor.timer(Duration::from_secs(1)).await;
            // 嵌套更新可能暂时无法访问窗口；实体仍存活就继续轮询，避免丢失托盘事件和停止收尾。
            let _ = cx.update(|window, cx| weak.update(cx, |ui, cx| ui.tick(window, cx)));
            if weak.upgrade().is_none() {
                break;
            }
        });
        let native = NativeWindow::new(window);
        if start_hidden && native.is_err() {
            native::show_startup_window(config.start_maximized);
            window.activate_window();
        }
        let mut footer = Footer::default();
        let now = Instant::now();
        match (initial_feedback, &native) {
            (_, Err(_)) if start_hidden => {
                footer.show(FeedbackKind::Error, "原生窗口初始化失败，已自动显示", now)
            }
            (Some(message), _) => footer.show(FeedbackKind::Error, message, now),
            (_, Err(error)) => {
                footer.show(FeedbackKind::Error, format!("窗口接线失败：{error:#}"), now)
            }
            _ if is_preview => footer.show(
                FeedbackKind::Info,
                "示例预览 · 使用模拟数据，编辑仅保留在本次窗口",
                now,
            ),
            _ => footer.show(FeedbackKind::Waiting, "正在恢复参与记录…", now),
        }
        let account_client = Rc::new(Account::new(is_preview, &config));
        let workspace_focus = cx.focus_handle();
        let detail_focus = DetailFocus {
            workspace: Some(workspace_focus.clone()),
            ..Default::default()
        };
        let medal_panel = cx.new(|cx| {
            let mut panel = crate::medal_panel::MedalPanel::new(
                shared.clone(),
                account_client.clone(),
                is_preview,
                &ui_preferences,
                &crate::room_open::RoomOpener::from_config(&config),
                window,
                cx,
            );
            panel.detail_focus = detail_focus.clone();
            panel
        });
        subscriptions.push(cx.subscribe(
            &medal_panel,
            |ui, _, event: &crate::medal_panel::ViewModeChanged, cx| {
                ui.ui_preferences.medals = event.0;
                ui.save_ui_preferences(cx);
            },
        ));
        subscriptions.push(cx.subscribe(
            &medal_panel,
            |ui, _, filters: &crate::ui_layout::MedalFilters, cx| {
                let scope_changed =
                    ui.ui_preferences.medal_filters.task_scope != filters.task_scope;
                ui.ui_preferences.medal_filters.clone_from(filters);
                if scope_changed {
                    ui.save_ui_preferences(cx);
                } else {
                    ui.preference_write.dirty = true;
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &medal_panel,
            |ui, _, event: &crate::medal_panel::OpenRoomDetail, cx| {
                ui.pending_medal_room_lookup = None;
                ui.pending_medal_detail = Some((event.uid, event.anchor, event.room));
                cx.notify();
            },
        ));
        let log_following = config.log_auto_scroll;
        let mut ui = Self {
            restore: LedgerRestore::new(is_preview, &config),
            config,
            shared,
            runner: None,
            recovered: None,
            restore_dialog: Rc::new(RefCell::new(RestoreDialogState::default())),
            restore_busy: false,
            restore_reloading: false,
            restore_backups: Vec::new(),
            restore_list_busy: false,
            restore_list_error: None,
            account_client,
            sign_in: None,
            health: Default::default(),
            medal_panel,
            tray,
            native: native.ok(),
            ui_suspended: false,
            idle_reclaim: IdleReclaim::default(),
            suspended_focus: None,
            page: Page::Dashboard,
            pending_filter: PendingFilter::All,
            ui_preferences,
            preference_write: Default::default(),
            setting_group: "界面",
            setting_search,
            changed_only: false,
            custom_only: false,
            log_section: settings::LOG_SECTIONS[0],
            display_section: DisplaySection::default(),
            history_tools_open: [false; 2],
            editors,
            saved_fields,
            accent_picker,
            room_input,
            removed_room: None,
            room_search,
            room_batch_mode: false,
            room_batch_selection: BTreeSet::new(),
            history_search,
            log_center,
            history_query: Default::default(),
            saved_history: Default::default(),
            history_exporting: false,
            history_result: Default::default(),
            history_reader: Default::default(),
            data_reads: Default::default(),
            history_clock: Default::default(),
            history_generation: 0,
            history_busy: false,
            history_slow: false,
            history_error: false,
            backup_busy: false,
            daily_backup: Default::default(),
            webdav,
            backup_sync,
            claim_saving: false,
            cookie_input,
            import_input,
            json_input,
            dirty: false,
            json_dirty: false,
            json_saving: false,
            account_tab: AccountTab::Login,
            footer,
            account: String::new(),
            rooms: Vec::new(),
            detail_focus,
            room_rows_cache: None,
            activity: Rc::new(crate::room_activity::ActivityIndex::default()),
            activity_revision: None,
            activity_sort: 0,
            activity_second: 0,
            red_alert_state: Default::default(),
            resources: Default::default(),
            performance: Default::default(),
            connections: Default::default(),
            exit_summary: String::new(),
            restore_summary: if is_preview {
                "预览模式不读写恢复标记".into()
            } else {
                "正在读取账本…".into()
            },
            automation: Default::default(),
            insights: Default::default(),
            analytics: Default::default(),
            prizes: Default::default(),
            search: Default::default(),
            profiles: Default::default(),
            system: Default::default(),
            desktop: Default::default(),
            maintenance: Default::default(),
            tools_tab: 0,
            tools_scroll: ScrollHandle::new(),
            sidebar_room_count: 0,
            logs: Vec::new(),
            log_following,
            saved_log_position: None,
            panels: RecordPanels::default(),
            log_scroll: ListState::new(0, ListAlignment::Top, px(60.)),
            expanded_panel: None,
            workspace_focus,
            sidebar_scroll: ScrollHandle::new(),
            empty_rooms_scroll: ScrollHandle::new(),
            room_scroll: UniformListScrollHandle::default(),
            record_scroll: Default::default(),
            settings_scroll: ScrollHandle::new(),
            account_scroll: ScrollHandle::new(),
            last_rooms_revision: None,
            wall_rooms_revision: None,
            medal_link_revision: (0, 0),
            last_logs_revision: None,
            last_records_revision: u64::MAX,
            record_snapshot: None,
            last_record_page: None,
            next_record_refresh: None,
            last_refresh: None,
            inbox: view::inbox::Inbox::new(is_preview),
            resume_at: None,
            started_at: None,
            timer_label: String::new(),
            pending_live: Vec::new(),
            pending_medal_detail: None,
            pending_medal_room_lookup: None,
            medal_detail_generation: 0,
            resource_slots: 0,
            stopping: false,
            exiting: false,
            preview: is_preview,
            last_task_progress: None,
            suppressed_terminal_task: None,
            _subscriptions: subscriptions,
            _timer: timer,
        };
        window.set_rem_size(px(crate::ui_layout::rem_size(ui.config.ui_font_size)));
        ui.workspace_focus.focus(window, cx);
        if ui.restore.pending() {
            ui.restore_ledger(cx);
        }
        ui.refresh(window, cx);
        ui
    }

    /// 在后台恢复账本并发布首份快照，成功后将账本留给下次启动的监控线程。
    /// 是否自动启动要等回调时再判断，因为用户可能在恢复期间暂停、改配置或请求退出。
    fn restore_ledger(&self, cx: &mut Context<Self>) {
        let ledger_started = Instant::now();
        let config = self.config.clone();
        let shared = self.shared.clone();
        let task = cx.background_executor().spawn(async move {
            let mut ledger = crate::ledger::Ledger::prepare(&store::dir(), &config, None, false)
                .context("恢复参与记录失败，启动监控时将重新校验")?;
            ledger.restore_hosts(&shared, &config.rooms);
            ledger.attach_view(shared.clone());
            ledger
                .reconcile_logged_draws(&shared)
                .context("恢复已保存开奖名单状态失败")?;
            Ok::<_, anyhow::Error>(ledger)
        });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |ui, cx| {
                let auto_start = ui.restore.finish(result.is_ok());
                if !ui.restore_reloading {
                    ui.system.finish_ledger(ledger_started.elapsed(), result.is_ok());
                } else {
                    ui.maintenance = Default::default();
                }
                ui.restore_summary = if result.is_ok() {
                    let view = ui.shared.lock().unwrap();
                    format!("账本载入完成 · 共 {} 条记录，其中 {} 条在内存工作集中", view.record_total, view.records.len())
                } else {
                    "账本载入失败，请检查运行日志后再启动监控。".into()
                };
                if ui.restore_reloading || result.is_err() {
                    ui.insights = Default::default();
                    ui.analytics = Default::default();
                    ui.prizes = Default::default();
                    ui.search = Default::default();
                    ui.automation.reset_after_restore();
                }
                ui.last_record_page = None;
                ui.last_refresh = None;
                let mut reload_error = None;
                if ui.restore_reloading {
                    ui.restore_reloading = false;
                    if ui.backup_sync.reloading {
                        ui.backup_sync.reloading = false;
                        if let Err(error) = &result {
                            ui.backup_sync.poisoned = true;
                            ui.backup_sync.failed = true;
                            ui.backup_sync.message.push_str(&format!(" 账本重载失败：{error:#}。已禁止业务写入，请使用安全退出并重启。"));
                        } else if ui.backup_sync.poisoned {
                            ui.backup_sync.message.push_str(" 账本重载完成，但仍禁止业务写入，请使用安全退出并重启。");
                        } else {
                            ui.backup_sync.message.push_str(" 账本重载完成，监控保持暂停。");
                        }
                    } else {
                        let mut state = ui.restore_dialog.borrow_mut();
                        state.applying = false;
                        state.done = result.is_ok();
                        if let Err(error) = &result {
                            let message = feature_host::restore_failure(
                                "备份已替换，但重新载入参与记录",
                                error,
                                "监控保持暂停。请重启程序后检查；在此之前不要再次恢复或改动数据目录。",
                            );
                            state.error = Some(message.clone());
                            reload_error = Some(message);
                        }
                    }
                    // 重载成功不能解除此前不完整提交留下的业务锁，安全退出入口仍可用。
                    ui.set_restore_busy(ui.backup_sync.poisoned, cx);
                }
                match result {
                    Ok(ledger) => {
                        ui.recovered = Some(ledger);
                        if ui.restore_dialog.borrow().done {
                            ui.footer.show(FeedbackKind::Info, "数据库恢复完成，监控保持暂停", Instant::now());
                        }
                        if auto_start && !ui.exiting {
                            ui.start(cx);
                        } else if !ui.exiting && ui.footer.current.as_ref().is_some_and(|f| f.message == "正在恢复参与记录…") {
                            let message = if ui.config.rooms.is_empty() {
                                "准备就绪 · 添加房间并保存账号后即可开始监控"
                            } else {
                                "参与记录已恢复，点击“开始监控”即可监控已添加的房间"
                            };
                            ui.footer.show(FeedbackKind::Info, message, Instant::now());
                        }
                    }
                    Err(error) => {
                        if let Some(message) = reload_error {
                            ui.shared.lock().unwrap().log(message);
                            ui.footer.show(FeedbackKind::Error, "账本载入失败，监控保持暂停", Instant::now());
                        } else {
                            ui.shared.lock().unwrap().log(format!("{error:#}"));
                        }
                        if !ui.exiting {ui.report(Err(error), "", cx);}
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    fn save_ui_preferences(&mut self, cx: &mut Context<Self>) {
        self.preference_write.dirty = true;
        self.flush_ui_preferences(false, cx);
        cx.notify();
    }

    fn flush_ui_preferences(&mut self, exiting: bool, cx: &mut Context<Self>) {
        if self.restore_busy {
            return;
        }
        let retrying = self.preference_write.retry_at.is_some();
        let result = self.preference_write.flush(Instant::now(), exiting, || {
            if self.preview {
                Ok(())
            } else {
                self.ui_preferences.save(&store::dir())
            }
        });
        if let Err(error) = result {
            if exiting {
                self.shared
                    .lock()
                    .unwrap()
                    .log(format!("退出时补存界面偏好失败：{error:#}"));
            } else if !retrying {
                self.report(Err(error.context("界面偏好尚未保存，将自动重试")), "", cx);
            }
        }
    }

    fn toggle_panel(&mut self, panel: DashboardPanel, window: &mut Window, cx: &mut Context<Self>) {
        let next = (self.expanded_panel != Some(panel)).then_some(panel);
        if self.expanded_panel == Some(DashboardPanel::Logs) || next == Some(DashboardPanel::Logs) {
            let position = LogPosition::capture(&self.log_scroll, &self.logs);
            position.restore(
                &self.log_scroll,
                &self.logs,
                self.log_following,
                &self.config,
            );
        }
        self.expanded_panel = next;
        if !self.ui_preferences.dashboard.logs {
            if next == Some(DashboardPanel::Logs) {
                self.refresh(window, cx);
            } else if self.last_logs_revision.is_some() {
                self.saved_log_position = Some(LogPosition::capture(&self.log_scroll, &self.logs));
                self.log_scroll.reset(0);
                self.logs = Vec::new();
                self.last_logs_revision = None;
            }
        }
        self.workspace_focus.focus(window, cx);
        cx.notify();
    }

    fn resume_log_following(&mut self, cx: &mut Context<Self>) {
        self.log_center.live_focus = None;
        self.log_following = true;
        self.log_scroll.scroll_to_end();
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.ui_preferences.sidebar_collapsed = !self.ui_preferences.sidebar_collapsed;
        self.save_ui_preferences(cx);
    }

    fn select_accent(&mut self, value: String, cx: &mut Context<Self>) {
        if let Some(index) = settings::SETTINGS
            .iter()
            .position(|d| d.key == "accent_color")
        {
            self.editors[index] = SettingEditor::Choice(value);
            self.form_changed(cx);
        }
    }

    fn field_changed(&self, index: usize, cx: &App) -> bool {
        let saved = &self.saved_fields[index];
        match &self.editors[index] {
            SettingEditor::Bool(value) => *value != (saved == "true"),
            SettingEditor::Choice(value) => value != saved,
            SettingEditor::Number(input) => input.read(cx).value().as_str() != saved,
            SettingEditor::Text(input) => input.read(cx).value().as_str() != saved,
        }
    }

    /// 只比较表单字段，避免每次输入都序列化配置里的全部房间和提醒名单。
    fn form_changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = (0..self.editors.len()).any(|i| self.field_changed(i, cx));
        cx.notify();
    }

    fn make_editors(
        saved_fields: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<SettingEditor> {
        settings::SETTINGS
            .iter()
            .zip(saved_fields.iter().cloned())
            .map(|(def, value)| match def.kind {
                SettingKind::Bool => SettingEditor::Bool(value == "true"),
                SettingKind::Choice { .. } => SettingEditor::Choice(value),
                SettingKind::Number { .. } => SettingEditor::Number(
                    cx.new(|cx| InputState::new(window, cx).default_value(value)),
                ),
                SettingKind::Text { .. } => SettingEditor::Text(
                    cx.new(|cx| TextareaState::new(window, cx).default_value(value)),
                ),
            })
            .collect()
    }
    fn report(&mut self, result: Result<()>, success: impl Into<String>, cx: &mut Context<Self>) {
        let now = Instant::now();
        match result {
            Ok(()) => self.footer.show(FeedbackKind::Info, success, now),
            Err(error) => {
                self.footer
                    .show(FeedbackKind::Error, format!("操作失败：{error:#}"), now)
            }
        }
        cx.notify();
    }
    fn sync_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_form(window, cx);
        self.sync_json(window, cx);
    }
    fn sync_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let color = picker_color(
            &self.config.accent_color,
            cx.theme().mode == ThemeMode::Dark,
        );
        self.accent_picker.update(cx, |picker, cx| {
            picker.set_open(false, cx);
            picker.set_value(color, window, cx);
        });
        self.saved_fields = settings::editor_values(&self.config).collect();
        for (editor, value) in self
            .editors
            .iter_mut()
            .zip(self.saved_fields.iter().cloned())
        {
            match editor {
                SettingEditor::Bool(checked) => *checked = value == "true",
                SettingEditor::Choice(selected) => *selected = value,
                SettingEditor::Number(input) => {
                    input.update(cx, |input, cx| input.set_value(value, window, cx))
                }
                SettingEditor::Text(input) => {
                    input.update(cx, |input, cx| input.set_value(value, window, cx))
                }
            }
        }
        self.dirty = false;
    }
    fn sync_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let json = config_json(&self.config);
        self.json_input
            .update(cx, |input, cx| input.set_value(json, window, cx));
        self.json_dirty = false;
    }
    /// 在配置副本上逐项校验，任何输入无效都不替换当前生效配置。
    fn draft(&self, cx: &App) -> Result<Config> {
        settings::draft(
            &self.config,
            self.editors.iter().map(|editor| match editor {
                SettingEditor::Bool(checked) => checked.to_string(),
                SettingEditor::Choice(selected) => selected.clone(),
                SettingEditor::Number(input) => input.read(cx).value().to_string(),
                SettingEditor::Text(input) => input.read(cx).value().to_string(),
            }),
        )
    }
    /// 统一校验、保存和热更新入口；预览仅应用内存状态，不写用户数据。
    /// 正式模式先应用变动的开机启动项，写配置失败时尝试恢复启动项。
    /// 保存成功后才通知监控线程，热更新失败不会回滚已经写入的配置文件。
    fn persist(
        &mut self,
        mut next: Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        next.validate()?;
        ensure!(!self.restore_busy, "正在恢复数据库，请稍候");
        ensure!(!self.stopping && !self.exiting, "正在停止监控，请稍候");
        if !self.preview {
            let startup_changed = next.start_with_windows != self.config.start_with_windows;
            if startup_changed {
                crate::startup::apply(next.start_with_windows)?;
            }
            store::save(&next).map_err(|error| {
                if startup_changed {
                    save_error(error, crate::startup::apply(self.config.start_with_windows))
                } else {
                    error
                }
            })?;
        }
        if !self.preview && self.config.rooms != next.rooms {
            // 房间被移除后，在途开播资料请求由回调身份校验作废，排队提醒同步清理。
            self.pending_live
                .retain(|source| next.rooms.contains(source));
            self.shared.lock().unwrap().notifications.retain(|n| {
                !matches!(n.kind,
                crate::notification::Kind::Live { source, .. } if !next.rooms.contains(&source))
            });
        }
        if let Some(runner) = &self.runner {
            runner.update_config(next.clone())?;
        } else {
            self.shared
                .lock()
                .unwrap()
                .configure_logs(Arc::new(next.clone()));
        }
        self.account_client.set_gaps(&next);
        if !self.preview && next != self.config {
            // 恢复期间导入或修改过配置时，留给用户核对参与设置后手动启动。
            self.restore.cancel_auto_start();
            self.shared.lock().unwrap().archive_config_change();
        }
        let resized = next.window_width != self.config.window_width
            || next.window_height != self.config.window_height;
        let appearance_changed = next.theme_mode != self.config.theme_mode
            || next.accent_color != self.config.accent_color
            || next.ui_font_size != self.config.ui_font_size;
        // 只在开关改变时更新阅读模式。设置页没有实时列表，重新开启时清除旧的阅读锚点。
        if next.log_auto_scroll != self.config.log_auto_scroll {
            self.log_following = next.log_auto_scroll;
            if self.log_following {
                self.saved_log_position = None;
                self.log_scroll.scroll_to_end();
            }
        }
        if next.rooms != self.config.rooms {
            self.room_rows_cache = None;
            self.removed_room = None;
            self.wall_rooms_revision = None;
        }
        self.config = next;
        let room_opener = crate::room_open::RoomOpener::from_config(&self.config);
        self.medal_panel
            .update(cx, |panel, _| panel.set_room_opener(room_opener));
        if appearance_changed {
            Theme::change(
                theme_mode(&self.config, window.appearance()),
                Some(window),
                cx,
            );
            apply_theme(&self.config, cx);
            window.set_rem_size(px(crate::ui_layout::rem_size(self.config.ui_font_size)));
        }
        if resized {
            if window.is_maximized() {
                window.zoom_window();
            }
            let display_size = window.display(cx).map(|display| display.bounds().size);
            window.resize(window_size(&self.config, display_size));
        }
        self.rooms
            .retain(|room| self.config.rooms.binary_search(&room.source).is_ok());
        self.prune_room_batch_selection();
        self.last_rooms_revision = None;
        self.last_record_page = None;
        self.last_refresh = None;
        Ok(())
    }
    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| {
            ensure!(
                !self.json_dirty,
                "高级 JSON 有未应用修改，请先应用或重置 JSON"
            );
            let next = self.draft(cx)?;
            self.persist(next, window, cx)
        })();
        if result.is_ok() {
            self.sync_editors(window, cx);
        }
        self.report(
            result,
            if self.preview {
                "示例设置已应用，仅本次预览有效"
            } else {
                "全部设置已保存并应用"
            },
            cx,
        );
    }
    /// 快捷主题操作只更新主题项，保留其余表单草稿，但禁止覆盖未应用的 JSON。
    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(
                !self.json_dirty,
                "高级 JSON 有未应用修改，请先应用或重置 JSON"
            );
            let mut next = self.config.clone();
            next.theme_mode = if cx.theme().mode == ThemeMode::Dark {
                "light"
            } else {
                "dark"
            }
            .into();
            self.persist(next, window, cx)?;
            for ((editor, saved), def) in self
                .editors
                .iter_mut()
                .zip(&mut self.saved_fields)
                .zip(settings::SETTINGS)
            {
                if def.key == "theme_mode" {
                    *editor = SettingEditor::Choice(self.config.theme_mode.clone());
                    saved.clone_from(&self.config.theme_mode);
                }
            }
            self.form_changed(cx);
            self.sync_json(window, cx);
            Ok(())
        })();
        self.report(result, "主题已保存", cx);
    }
    fn json_save_as_disabled(&self) -> bool {
        self.preview || self.exiting || self.restore_busy || self.json_saving
    }

    fn save_json_as(&mut self, cx: &mut Context<Self>) {
        if self.json_save_as_disabled() {
            return;
        }
        let stamp = crate::model::local_time().replace(['-', ':', ' '], "");
        let name = format!("bili-config-{stamp}.json");
        let selected = cx.prompt_for_new_path(Path::new(""), Some(&name));
        self.save_json_selection(async move { selected.await.context("另存为窗口意外关闭")? }, cx);
    }

    /// 等待文件选择前取编辑区快照，不走配置应用路径，也不清除草稿标记。
    fn save_json_selection(
        &mut self,
        selected: impl std::future::Future<Output = Result<Option<std::path::PathBuf>>> + 'static,
        cx: &mut Context<Self>,
    ) {
        let text = self.json_input.read(cx).value().to_string();
        self.json_saving = true;
        cx.notify();
        cx.spawn(async move |weak, cx| {
            let result = match selected.await {
                Ok(Some(path)) => cx
                    .background_executor()
                    .spawn(async move { store::save_json_copy(path, &text) })
                    .await
                    .map(Some),
                Ok(None) => Ok(None),
                Err(error) => Err(error.context("无法选择 JSON 保存位置")),
            };
            let _ = weak.update(cx, |ui, cx| {
                ui.json_saving = false;
                match result {
                    Ok(Some(path)) => {
                        ui.report(Ok(()), format!("编辑区副本已保存到 {}", path.display()), cx)
                    }
                    Ok(None) => cx.notify(),
                    Err(error) => ui.report(Err(error), "", cx),
                }
            });
        })
        .detach();
    }

    fn save_json(&mut self, exit_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.json_input.read(cx).value();
        let result = (|| -> Result<()> {
            ensure!(!self.dirty, "设置表单有未保存修改，请先保存或放弃修改");
            ensure!(
                !self.stopping && !self.exiting && !self.restore_busy,
                "当前操作尚未结束，请稍候"
            );
            let (next, warning) = store::import_settings(&text, self.runner.is_some())?;
            self.preview_json_import(next, warning, text.to_string(), exit_after, window, cx);
            Ok(())
        })();
        self.report(result, "已打开配置差异预览；确认后才会应用 JSON", cx);
    }
    fn room_filter_changed(&mut self, cx: &mut Context<Self>) {
        self.room_rows_cache = None;
        self.ui_preferences.room_search = self.room_search.read(cx).value().to_string();
        self.prune_room_batch_selection();
        self.preference_write.dirty = true;
        self.room_scroll
            .scroll_to_item_strict(0, ScrollStrategy::Top);
        cx.notify();
    }
    fn clear_room_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ui_preferences.room_group = None;
        self.ui_preferences.room_filter = Default::default();
        self.room_search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.room_filter_changed(cx);
    }
    fn add_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.stopping && !self.exiting, "正在停止监控，请稍候");
            ensure!(
                !self.json_dirty,
                "高级 JSON 有未应用修改，请先应用或重置 JSON"
            );
            let id = room_id(&self.room_input.read(cx).value())
                .context("请输入有效房间号或直播间链接")?;
            ensure!(!self.config.rooms.contains(&id), "该房间已在列表中");
            let mut next = self.config.clone();
            next.rooms.push(id);
            self.persist(next, window, cx)?;
            self.sync_json(window, cx);
            self.room_input
                .update(cx, |input, cx| input.set_value("", window, cx));
            Ok(())
        })();
        self.last_refresh = None;
        self.report(result, "房间已添加", cx);
    }
    fn sync_wall_rooms(&mut self, cx: &mut Context<Self>) {
        self.medal_panel.update(cx, |panel, cx| {
            panel.sync_monitored_rooms(
                &self.config.rooms,
                &self.shared,
                &mut self.wall_rooms_revision,
                cx,
            )
        });
    }

    /// 只在账号、账本或活动时间边界变化时更新投影。秒级倒计时复用原索引。
    fn sync_activity(&mut self, cx: &mut Context<Self>) {
        let now = crate::model::now();
        let uid = self.account_client.current().filter(|api| !api.expired())
            .and_then(|api| api.local_medal_uid()).unwrap_or(0);
        let second = self.activity_second != now;
        let changed = {
            let state = self.shared.lock().unwrap();
            let key = Some((state.records_revision, state.account_generation, uid));
            let changed = self.activity_revision != key || now >= self.activity.next_change()
                || now < self.activity_second;
            if changed {
                self.activity = Rc::new(crate::room_activity::ActivityIndex::build(&state.records, uid, now));
                self.activity_revision = key;
                if matches!(self.activity_sort, 1 | 2) { self.room_rows_cache = None; }
            }
            changed
        };
        self.activity_second = now;
        if !self.ui_suspended && (changed || (second && self.activity.iter().any(|(_, a)| a.next_end > now))) {
            if self.page == Page::Medals {
                self.medal_panel.update(cx, |panel, cx| panel.set_activity(self.activity.clone(), cx));
            }
            if matches!(self.page, Page::Dashboard | Page::Medals) { cx.notify(); }
        } else if changed && self.page == Page::Medals {
            self.medal_panel.update(cx, |panel, cx| panel.set_activity(self.activity.clone(), cx));
        }
        if second || changed { self.tick_red_alerts(cx); }
    }

    fn linked_medal(&self, anchor: u64, room: u64, cx: &App) -> Option<crate::medal::Medal> {
        let api = self.account_client.current()?;
        if self.preview || api.expired() {
            return None;
        }
        self.medal_panel
            .read(cx)
            .linked_medal(api.local_medal_uid()?, anchor, room)
    }

    fn go_to_medal(&mut self, anchor: u64, room: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.restore_busy || self.exiting || self.preview {
            return;
        }
        let uid = self
            .account_client
            .current()
            .filter(|api| !api.expired())
            .and_then(|api| api.local_medal_uid());
        if uid.is_some_and(|uid| {
            self.medal_panel.update(cx, |panel, cx| {
                panel.locate_medal(uid, anchor, room, window, cx)
            })
        }) {
            self.navigate(Page::Medals, window, cx);
        } else {
            self.report(
                Err(anyhow::anyhow!("账号或勋章已变化，请刷新勋章墙后重试")),
                "",
                cx,
            );
        }
    }

    fn add_medal_room_to_monitor(
        &mut self,
        uid: u64,
        anchor: u64,
        room: u64,
        allow_add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = (|| -> Result<(u64, bool)> {
            ensure!(!self.preview, "示例预览不修改直播列表");
            ensure!(uid > 0 && anchor > 0, "勋章主播信息无效，请刷新勋章墙");
            ensure!(!self.exiting, "正在退出");
            let api = self.account_client.api()?;
            ensure!(
                !api.expired() && api.local_medal_uid() == Some(uid),
                "当前登录账号与勋章墙不一致或已过期，请刷新勋章墙后重试"
            );
            let medal = self
                .medal_panel
                .read(cx)
                .room_detail_medal(uid, anchor, room)
                .ok_or_else(|| anyhow::anyhow!("勋章主播或房间已变化，请刷新勋章墙后重试"))?;
            let recent = api.recent_room(anchor, medal.link_room());
            let (source, room) = resolve_medal_room(
                &medal,
                recent,
                &self.config.rooms,
                &self.shared.lock().unwrap_or_else(|e| e.into_inner()).rooms,
            )?;
            ensure!(
                room > 0,
                "勋章墙没有可用的直播间号，暂时无法加入直播列表；请刷新勋章墙后重试"
            );
            let added = if self.config.rooms.contains(&source) {
                false
            } else {
                ensure!(allow_add, "房间已移除，请重新打开详情");
                ensure!(
                    !self.json_dirty,
                    "高级 JSON 有未应用修改，请先应用或重置 JSON"
                );
                ensure!(!self.stopping, "正在停止监控，请稍候");
                let mut next = self.config.clone();
                next.rooms.push(room);
                self.persist(next, window, cx)?;
                self.sync_json(window, cx);
                true
            };
            Ok((source, added))
        })();
        match result {
            Ok((room, added)) => {
                // 点击来自详情操作；关掉详情再定位工作台，避免成功反馈被模态层遮住。
                window.close_dialog(cx);
                // 复用工作台现有筛选定位，不自动开启开播提醒；用户仍可在对应行单独决定。
                self.ui_preferences.room_group = None;
                self.ui_preferences.room_filter = Default::default();
                self.room_search.update(cx, |input, cx| {
                    input.set_value(format!("#{room}"), window, cx)
                });
                self.navigate(Page::Dashboard, window, cx);
                self.room_filter_changed(cx);
                self.report(
                    Ok(()),
                    if added {
                        "已加入直播列表；工作台开始监控后会更新状态，开播提醒默认关闭"
                    } else {
                        "该房间已在直播列表，已定位到工作台"
                    },
                    cx,
                );
            }
            Err(error) => self.report(Err(error), "", cx),
        }
    }
    fn toggle_live_notice(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let mut next = self.config.clone();
        let enable = !next.live_notice_rooms.contains(&id);
        let result = (|| -> Result<()> {
            ensure!(!self.json_dirty, "请先应用或重置高级 JSON");
            ensure!(next.rooms.contains(&id), "房间已移除");
            if enable {
                next.live_notice_rooms.push(id);
            } else {
                next.live_notice_rooms.retain(|r| *r != id);
            }
            self.persist(next, window, cx)?;
            self.sync_json(window, cx);
            Ok(())
        })();
        let message = if !enable {
            "已关闭该房间的开播提醒"
        } else if !self.config.notify_live {
            "已保存，请在系统通知设置中开启开播提醒"
        } else {
            "已开启该房间的开播提醒"
        };
        self.report(result, message, cx);
    }
    fn remove_room(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.stopping && !self.exiting, "正在停止监控，请稍候");
            ensure!(
                !self.json_dirty,
                "高级 JSON 有未应用修改，请先应用或重置 JSON"
            );
            let mut next = self.config.clone();
            ensure!(next.rooms.contains(&id), "房间已移除");
            let notify = next.live_notice_rooms.contains(&id);
            next.rooms.retain(|room| *room != id);
            self.persist(next, window, cx)?;
            self.removed_room = Some((id, notify, Instant::now()));
            self.sync_json(window, cx);
            self.rooms.retain(|room| room.source != id);
            Ok(())
        })();
        self.last_refresh = None;
        self.report(result, "已移除房间", cx);
    }
    /// 仅以已生效且没有待保存草稿的配置启动。监控和勋章各自排队，共享同一客户端的冷却状态。
    fn start(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.preview, "示例预览不连接账号或网络");
            ensure!(!self.restore_busy, "正在恢复数据库，请稍候");
            ensure!(
                !self.restore.pending() && !self.exiting,
                "正在恢复记录或退出，请稍候"
            );
            ensure!(self.runner.is_none(), "监控已在运行");
            ensure!(
                !self.dirty && !self.json_dirty,
                "有未保存的设置，请先保存或放弃修改"
            );
            ensure!(!self.config.rooms.is_empty(), "请先添加房间");
            let api = self.account_client.api()?;
            self.runner = Some(Runner::start(
                self.config.clone(),
                api,
                self.shared.clone(),
                self.recovered.take(),
                self.medal_panel.read(cx).scope_wall(),
                &self.ui_preferences.room_labels,
            )?);
            self.stopping = false;
            self.resume_at = None;
            self.started_at = Some(Instant::now());
            self.shared
                .lock()
                .unwrap()
                .event(LogEvent::Monitor, "正在校验参与记录");
            Ok(())
        })();
        self.report(result, "正在启动监控", cx);
    }
    /// 房间监控与勋章批次独立，退出时再统一结束。
    fn stop(&mut self, cx: &mut Context<Self>) {
        self.automation.hold_current_window();
        self.restore.cancel_auto_start();
        self.resume_at = None;
        if let Some(runner) = &self.runner {
            runner.stop();
            self.stopping = true;
        }
        if self.stopping {
            self.footer.show(
                FeedbackKind::Waiting,
                "正在暂停，等待后台请求安全结束",
                Instant::now(),
            );
            cx.notify();
            return;
        }
        self.report(Ok(()), "监控已暂停", cx);
    }
    /// 通知监控和勋章任务停止，后台任务结束后补存最后的界面偏好。
    fn request_exit(&mut self, cx: &mut Context<Self>) {
        if self.restore_busy {
            return;
        }
        self.resume_at = None;
        self.sign_in = None;
        self.exiting = true;
        self.medal_panel.update(cx, |panel, cx| panel.shutdown(cx));
        if let Some(runner) = &self.runner {
            runner.stop();
            self.stopping = true;
        }
        if self.ready_to_exit(cx) {
            self.flush_ui_preferences(true, cx);
            cx.quit();
        } else {
            self.footer.show(
                FeedbackKind::Waiting,
                "正在安全退出，等待后台任务结束…",
                Instant::now(),
            );
            cx.notify();
        }
    }
    fn ready_to_exit(&self, cx: &App) -> bool {
        !self.data_directory_gate(cx).blocks_exit()
            && !self.inbox.history_busy()
            && !self.maintenance.busy()
            && !self.json_saving
    }
    fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.restore_busy {
            return;
        }
        let result = (|| -> Result<()> {
            let tray = self.tray.as_ref().context("示例预览不隐藏到托盘")?;
            // 必须先确认托盘可用再隐藏，避免主窗口隐藏后失去恢复入口。
            tray.install()?;
            self.native.context("窗口句柄不可用，无法隐藏")?.hide();
            Ok(())
        })();
        self.report(result, "窗口已隐藏，可从托盘恢复", cx);
        self.sync_visibility(window, cx);
    }

    /// 工作台和日志中心共用实时列表，只释放展示副本，后台队列继续更新。
    fn release_live_view(&mut self) {
        self.saved_log_position = Some(LogPosition::capture(&self.log_scroll, self.visible_logs()));
        self.log_scroll.reset(0);
        self.log_center.release_live_rows();
        self.rooms = Vec::new();
        self.room_rows_cache = None;
        self.logs = Vec::new();
        self.last_logs_revision = None;
        self.last_rooms_revision = None;
    }

    /// 只在隐藏/最小化状态边沿执行挂起与恢复；失去焦点不会触发资源释放。
    fn sync_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let background = self.native.is_some_and(NativeWindow::background);
        if background == self.ui_suspended {
            return;
        }
        self.ui_suspended = background;
        if background {
            self.footer.hover(false, Instant::now());
        }
        self.idle_reclaim
            .visibility_changed(background, Instant::now());
        self.last_rooms_revision = None;
        self.last_records_revision = u64::MAX;
        self.last_record_page = None;
        self.next_record_refresh = None;
        if background {
            // 保留编辑器实体及其撤销、草稿状态，只释放可重建的展示快照、图片资源和旧帧。
            self.suspended_focus = window.focused(cx);
            window.blur(cx);
            if self.page.shows_live_logs() {
                self.release_live_view();
            } else if self.page == Page::LogArchive {
                self.log_center.release_page();
            }
            self.remember_record_position();
            self.panels = RecordPanels::default();
            self.record_snapshot = None;
            self.clear_history();
            // 房间虚拟列表的句柄只记偏移和行高，保留它即可恢复原来的阅读位置。
            self.record_scroll.suspend();
            for scroll in [&mut self.settings_scroll, &mut self.account_scroll] {
                let offset = scroll.offset();
                *scroll = ScrollHandle::new();
                scroll.set_offset(offset);
            }
            self.medal_panel
                .update(cx, |panel, cx| panel.suspend_ui(window, cx));
            let weak = cx.weak_entity();
            // 隐藏窗口不再正常绘帧；延后两次空绘制且不呈现，先释放旧帧，
            // 再释放因旧帧存活而被 GPUI 保留的文本布局。执行前复核窗口仍在挂起中。
            window.defer(cx, move |window, cx| {
                if weak.upgrade().is_some_and(|ui| ui.read(cx).ui_suspended) {
                    window.refresh();
                    window.draw(cx).clear(cx);
                    window.refresh();
                    window.draw(cx).clear(cx);
                }
            });
        } else {
            if let Some(focus) = self.suspended_focus.take() {
                window.focus(&focus, cx);
            }
            if self.page == Page::LogArchive {
                self.search_logs(cx);
            }
            self.refresh(window, cx);
            self.medal_panel.update(cx, |panel, cx| {
                panel.tick(window, cx, self.page == Page::Medals)
            });
        }
        cx.notify();
    }
    fn test_notice(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(
                self.config.notifications_enabled,
                "请先保存开启系统通知的设置"
            );
            self.tray
                .as_ref()
                .context("示例预览不发送系统通知")?
                .send_test(&self.config, None)
        })();
        self.report(result, "正在发送测试通知…", cx);
    }
    // 图片测试通知复用系统通知链路：生成一张离线示例图并作为 hero 图发送，便于验证带图横幅显示。
    fn test_notice_image(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(
                self.config.notifications_enabled,
                "请先保存开启系统通知的设置"
            );
            let tray = self.tray.as_ref().context("示例预览不发送系统通知")?;
            let image = crate::prize_image::test_image(&store::dir().join("prize-images"))?;
            tray.send_test(&self.config, Some(image))
        })();
        self.report(result, "正在发送图片测试通知…", cx);
    }
    /// 两类账号任务均结束后才替换凭据，并清理旧 Api、勋章视图及任务弹幕草稿。
    fn save_cookie(&mut self, verified: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.restore_busy {
            return;
        }
        let result = (|| -> Result<()> {
            ensure!(!self.preview && !self.exiting, "当前无法保存账号");
            ensure!(self.runner.is_none(), "请先暂停监控");
            ensure!(!self.medal_panel.read(cx).busy(), "请先停止勋章任务");
            if verified {
                let Some(crate::login::Step::Ready(candidate)) =
                    self.sign_in.as_ref().map(|login| &login.step)
                else {
                    anyhow::bail!("请先完成登录并核对账号");
                };
                store::save_cookie(&candidate.session)?;
                self.health = Default::default();
                self.health.last_result = Some(system::LoginResult::Verified);
                self.health.message = format!("已登录 · {}", candidate.label);
            } else {
                ensure!(self.sign_in.is_none(), "请先取消当前登录");
                let cookie = self.cookie_input.read(cx).value();
                ensure!(!cookie.trim().is_empty(), "请粘贴 Cookie");
                store::save_cookie(cookie.trim())?;
                self.health = Default::default();
            }
            self.sign_in = None;
            self.clear_login_warning();
            self.restore.cancel_auto_start();
            self.automation.hold_current_window();
            self.account_client.reset(&self.shared, &mut self.account);
            self.pending_medal_detail = None;
            self.pending_medal_room_lookup = None;
            self.resume_at = None;
            self.inbox.reset_account();
            self.activity_revision = None;
            self.red_alert_state = Default::default();
            self.sync_activity(cx);
            self.medal_panel
                .update(cx, |panel, cx| panel.reset(window, cx))
        })();
        if result.is_ok() {
            self.cookie_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.report(result, "账号已通过 Windows 加密保存", cx);
    }
    fn import_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(
                !path.as_os_str().is_empty(),
                "请先选择配置文件或输入文件路径"
            );
            ensure!(self.runner.is_none(), "请先暂停监控");
            ensure!(!self.medal_panel.read(cx).busy(), "请先结束勋章任务");
            ensure!(
                !self.dirty && !self.json_dirty,
                "请先保存或放弃未保存的设置"
            );
            ensure!(
                std::fs::metadata(path)?.len() <= 2 * 1024 * 1024,
                "配置文件超过 2 MiB 限制"
            );
            let text = std::fs::read_to_string(path).context("读取配置文件失败")?;
            let (next, warning) = store::import_settings(&text, false)?;
            self.preview_import(next, warning, window, cx);
            Ok(())
        })();
        if result.is_err() {
            self.report(result, "", cx);
        }
    }
    /// 文件选择器只填写路径，不自动导入；用户取消不作为错误提示。
    fn browse_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择配置 JSON".into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            let result = paths.await;
            let _ = cx.update(|window, cx| {
                weak.update(cx, |ui, cx| match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            ui.import_input.update(cx, |input, cx| {
                                input.set_value(path.to_string_lossy().to_string(), window, cx)
                            });
                            cx.notify();
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => ui.report(Err(error), "", cx),
                    Err(_) => ui.report(Err(anyhow::anyhow!("文件选择器已关闭")), "", cx),
                })
            });
        })
        .detach();
    }
    /// 仅填写播放器路径并选定自定义方式，不自动保存或启动程序。
    fn browse_room_program(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择直播间播放器程序（.exe）".into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            let result = paths.await;
            let _ = cx.update(|window, cx| {
                weak.update(cx, |ui, cx| match result {
                    Ok(Ok(Some(paths))) => {
                        let Some(path) = paths.first() else {
                            return;
                        };
                        let Some(index) = settings::SETTINGS
                            .iter()
                            .position(|def| def.key == "room_open_program")
                        else {
                            return;
                        };
                        let SettingEditor::Text(input) = &ui.editors[index] else {
                            return;
                        };
                        input.update(cx, |input, cx| {
                            input.set_value(path.to_string_lossy().to_string(), window, cx)
                        });
                        if ui.config.room_open_mode == "browser" {
                            if let Some(mode) = settings::SETTINGS
                                .iter()
                                .position(|def| def.key == "room_open_mode")
                            {
                                ui.editors[mode] = SettingEditor::Choice("custom".into());
                            }
                        }
                        ui.form_changed(cx);
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => ui.report(Err(error), "", cx),
                    Err(_) => ui.report(Err(anyhow::anyhow!("文件选择器已关闭")), "", cx),
                })
            });
        })
        .detach();
    }
    /// 导出当前生效配置，不导出表单/JSON 草稿；Cookie 单独保存，不属于 Config。
    fn export(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<std::path::PathBuf> {
            ensure!(!self.preview, "示例预览不写入数据目录");
            ensure!(!self.restore_busy, "正在恢复数据库，请稍候");
            store::export_config(&self.config, &store::dir())
        })();
        match result {
            Ok(path) => self.report(Ok(()), format!("配置已导出到 {}", path.display()), cx),
            Err(error) => self.report(Err(error), "", cx),
        }
    }
    fn backup_database(&mut self, cx: &mut Context<Self>) {
        self.create_backup_bundle(false, cx);
    }
    fn open_data(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.preview, "示例预览不打开本地数据目录");
            std::fs::create_dir_all(store::dir())?;
            open_target(&store::dir().to_string_lossy())
        })();
        self.report(result, "已打开数据目录", cx);
    }
    fn open_room(&mut self, room: u64, cx: &mut Context<Self>) -> bool {
        let result = (|| -> Result<crate::room_open::OpenOutcome> {
            ensure!(!self.preview, "示例预览不打开外部直播间");
            crate::room_open::RoomOpener::from_config(&self.config).open(room)
        })();
        let opened = result.is_ok();
        match result {
            Ok(outcome) => self.report(Ok(()), outcome.message(), cx),
            Err(error) => self.report(Err(error), "", cx),
        }
        opened
    }
    /// 固定轻量轮询处理托盘、线程回收及通知；后台挂起时跳过展示快照刷新。
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.exiting {
            self.inbox.set_account_uid(self.account_client.cached_uid());
        }
        if self.inbox.poll_history() {
            cx.notify();
            window.refresh();
        }
        if let Some((uid, anchor, room)) = self.pending_medal_detail.take() {
            self.open_medal_room_detail(uid, anchor, room, window, cx);
        }
        if self.inbox.expire(Instant::now()) {
            cx.notify();
        }
        if self
            .removed_room
            .is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(30))
        {
            self.removed_room = None;
            cx.notify();
        }
        // 合并连续输入，沿用现有一秒轮询。退出时在实际关闭前强制补写一次。
        if !self.exiting {
            self.flush_ui_preferences(false, cx);
        }
        let events = self
            .tray
            .as_ref()
            .map(|tray| tray.poll())
            .unwrap_or_default();
        for event in events {
            match event {
                tray::Event::Restore => {
                    if let Some(native) = self.native {
                        native.restore(window);
                    }
                }
                tray::Event::Activate(target) => self.activate_notice(target, window, cx),
                tray::Event::TestSent { native, image } => self.report(
                    Ok(()),
                    match (native, image) {
                        (true, true) => "Windows 已接受图片测试通知，图片与显示效果受系统设置影响",
                        (true, false) => "Windows 已接受测试通知，显示与声音受系统设置影响",
                        (false, true) => "已使用兼容托盘通知；兼容气泡不支持图片，仅显示文字",
                        (false, false) => "已使用兼容托盘通知，显示时长由系统决定",
                    },
                    cx,
                ),
                tray::Event::TaskNotificationError(error) => {
                    // 任务通知失败不降级为普通提醒，避免每秒占用页脚；保留日志供诊断。
                    self.shared.lock().unwrap().log(error);
                }
                tray::Event::NoticeError(error, fallback) => {
                    self.shared
                        .lock()
                        .unwrap()
                        .log(format!("系统通知发送失败：{error}"));
                    if let Some(notice) = fallback {
                        if notice.eligible(&self.config) && !self.exiting {
                            notice.defer_in_app(&mut self.shared.lock().unwrap());
                        }
                    } else {
                        self.report(Err(anyhow::anyhow!(error)), "", cx);
                    }
                }
                tray::Event::NoticeFallback(notice) => {
                    if notice.eligible(&self.config) && !self.exiting {
                        notice.defer_in_app(&mut self.shared.lock().unwrap());
                    }
                }
                tray::Event::Pause
                    if self.runner.is_some()
                        && !self.stopping
                        && !self.exiting
                        && !self.restore_busy =>
                {
                    self.stop(cx)
                }
                tray::Event::Start
                    if self.runner.is_none()
                        && !self.stopping
                        && !self.exiting
                        && !self.restore_busy =>
                {
                    self.start(cx)
                }
                tray::Event::PauseFor(minutes)
                    if matches!(minutes, 30 | 60)
                        && self.runner.is_some()
                        && !self.stopping
                        && !self.exiting
                        && !self.restore_busy =>
                {
                    self.stop(cx);
                    self.resume_at = Some(Instant::now() + Duration::from_secs(minutes * 60));
                }
                tray::Event::CancelResume if self.resume_at.take().is_some() => {
                    self.report(Ok(()), "已取消定时恢复，监控保持暂停", cx)
                }
                tray::Event::Pause
                | tray::Event::Start
                | tray::Event::PauseFor(_)
                | tray::Event::CancelResume => (),
                tray::Event::Exit if !self.restore_busy => self.confirm_exit(window, cx),
                tray::Event::Exit => (),
                tray::Event::Error(error) => {
                    self.report(Err(anyhow::anyhow!(error)), "", cx);
                    if let Some(native) = self.native {
                        native.restore(window);
                    }
                }
            }
        }
        self.tick_desktop(window, cx);
        self.sync_visibility(window, cx);
        self.tick_login(cx);
        if !self.exiting && !self.restore_busy {
            self.tick_automation(cx);
            self.tick_resources(cx);
            self.tick_system(cx);
            self.tick_connections(cx);
            self.tick_performance();
            self.sync_activity(cx);
        }
        // 先处理唤回、退出和原生可见性变化。不要在持有后台状态锁时整理堆。
        if !self.exiting && self.idle_reclaim.take_due(Instant::now()) {
            native::reclaim_idle_memory();
        }
        if self.page == Page::Medals && !self.ui_suspended {
            self.sync_wall_rooms(cx);
        }
        let medals_finished = self.medal_panel.update(cx, |panel, cx| {
            let busy = panel.busy();
            panel.tick(window, cx, !self.ui_suspended && self.page == Page::Medals);
            busy && !panel.busy()
        });
        if self.page == Page::Dashboard && !self.ui_suspended {
            let revision = self.medal_panel.read(cx).link_revision();
            if self.medal_link_revision != revision {
                self.medal_link_revision = revision;
                cx.notify();
            }
        }
        if medals_finished && !self.ui_suspended {
            // 后台任务结束时，工作台快捷入口及账号页也要解除禁用。
            cx.notify();
        }
        self.sync_task_notification(cx);
        if !self.ui_suspended {
            if self.page == Page::LogArchive {
                self.log_service_status(cx);
            }
            let mode = theme_mode(&self.config, window.appearance());
            if cx.theme().mode != mode {
                Theme::change(mode, Some(window), cx);
                apply_theme(&self.config, cx);
            }
        }
        let now = Instant::now();
        if self.footer.expire(now) && !self.ui_suspended {
            cx.notify();
        }
        if self.runner.as_ref().is_some_and(Runner::finished) {
            self.runner.take();
            self.automation.hold_current_window();
            self.started_at = None;
            if !self.exiting && !self.footer.current.as_ref().is_some_and(Feedback::is_error) {
                let message = if self.stopping {
                    "监控已暂停"
                } else {
                    "监控已结束，详情见运行动态"
                };
                self.footer.show(FeedbackKind::Info, message, now);
            }
            self.stopping = false;
            self.last_refresh = None;
            cx.notify();
        }
        feature_host::tick_restore(self, window, cx);
        self.advance_backup_sync(window, cx);
        self.update_monitor_status(now, cx);
        feature_host::tick_daily(self, now, cx);
        self.check_webdav_daily(now, cx);
        if self.exiting && self.ready_to_exit(cx) {
            self.flush_ui_preferences(true, cx);
            cx.quit();
            return;
        }
        let background = self.notification_background();
        let (notice, warning) = {
            let mut state = self.shared.lock().unwrap();
            // 先移除过期和已关闭分类的提醒；登录恢复后不再发送过期的失效提醒。
            state.notifications.retain(|notice| {
                notice.eligible(&self.config)
                    && (notice.kind != crate::notification::Kind::LoginExpired
                        || self.health.expired)
            });
            // 系统通知不再被页内提示的 10 秒节流或可选资源阻塞：可选资源只占用有界并发
            // 槽位，槽位占满时带图提醒暂缓出队，其余提醒每秒照常派发。
            let notice = if !self.exiting && !self.preview {
                crate::notification::take_ready(
                    &mut state,
                    &self.config,
                    background,
                    self.tray.is_some(),
                    self.inbox.muted() || (!self.ui_suspended && self.footer.current.is_none()),
                    self.in_standby() || self.resource_slots < RESOURCE_SLOTS,
                )
            } else {
                None
            };
            // 留给事件提示的显示位置不能被同一轮日志警告抢占。
            let warning = if notice.is_some()
                || self.ui_suspended
                || self.exiting
                || !self.footer.accepts_warning()
            {
                None
            } else {
                state.logs.take_warning()
            };
            (notice, warning)
        };
        if warning.is_some_and(|line| self.footer.warn(line, now)) {
            cx.notify();
        }
        if let Some(mut notice) = notice {
            if self.in_standby()
                || notice.is_red_alert()
                || self.inbox.muted()
                || self.tray.is_none()
                || notice.channel(&self.config, background) == crate::notification::Channel::InApp
            {
                self.dispatch_notice(notice, None, None, cx);
            } else if let crate::notification::Kind::Live {
                source,
                room,
                anchor,
            } = notice.kind
            {
                let request = Rc::new(source);
                self.pending_live.push(request.clone());
                self.resource_slots += 1;
                let task = cx.background_executor().spawn(async move {
                    crate::medal_avatar::live_profile(&store::dir(), room, anchor)
                });
                cx.spawn(async move |weak, cx| {
                    let (name, avatar) = task.await;
                    let _ = weak.update(cx, |ui, cx| {
                        ui.resource_slots = ui.resource_slots.saturating_sub(1);
                        if !finish_live_request(&mut ui.pending_live, &request) {
                            return;
                        }
                        if !notice.is_current_for(&ui.shared.lock().unwrap()) {
                            return;
                        }
                        if !ui.config.rooms.contains(&source) || ui.exiting {
                            return;
                        }
                        if !name.trim().is_empty() {
                            notice.title = crate::notification::live_title(&name);
                        }
                        ui.dispatch_notice(notice, avatar, None, cx);
                    });
                })
                .detach();
            } else if matches!(
                notice.kind,
                crate::notification::Kind::Win(_) | crate::notification::Kind::RedDiscovery(_)
            ) {
                let image_url = notice.image_url.clone();
                let use_default = matches!(
                    notice.kind,
                    crate::notification::Kind::RedDiscovery(_)
                        | crate::notification::Kind::Win(crate::notification::RecordId {
                            red: true,
                            ..
                        })
                );
                if image_url.is_some() || use_default {
                    self.resource_slots += 1;
                    let directory = store::dir().join("prize-images");
                    let task = cx.background_executor().spawn(async move {
                        image_url
                            .and_then(|url| crate::prize_image::cached_image(&directory, &url))
                            .or_else(|| {
                                use_default
                                    .then(|| crate::prize_image::default_red_image(&directory))
                                    .flatten()
                            })
                    });
                    cx.spawn(async move |weak, cx| {
                        let image = task.await;
                        let _ = weak.update(cx, |ui, cx| {
                            ui.resource_slots = ui.resource_slots.saturating_sub(1);
                            // 迟到图片只参与本次派发，不产生第二条系统横幅。
                            ui.dispatch_notice(notice, None, image, cx);
                        });
                    })
                    .detach();
                } else {
                    self.dispatch_notice(notice, None, None, cx);
                }
            } else {
                self.dispatch_notice(notice, None, None, cx);
            }
        }
        // 降低展示快照频率，不影响托盘、通知、任务或网络调度。
        let interval = self.display_interval();
        if !self.ui_suspended
            && self
                .last_refresh
                .is_none_or(|last| last.elapsed().as_secs() >= interval)
        {
            self.refresh(window, cx);
        }
    }
    fn notification_background(&self) -> bool {
        self.config.notification_background_only
            && self
                .native
                .is_some_and(NativeWindow::notification_background)
    }
    /// 每秒从共享勋章状态复制轻量任务快照；不读取 MedalPanel 的可见 `view`。
    /// 任务通知只尊重总开关并强制后台，前台、预览、退出或无托盘时撤回已展示批次。
    fn sync_task_notification(&mut self, cx: &mut Context<Self>) {
        let allowed = self.config.notifications_enabled
            && self
                .native
                .is_some_and(NativeWindow::notification_background)
            && !self.exiting
            && !self.preview;
        // 无论是否允许展示都读取轻量快照：前台完成/终止的批次必须被记录并抑制，避免切后台补发过期完成通知。
        let progress = self.medal_panel.read(cx).task_progress();
        let Some(tray) = self.tray.as_ref() else {
            self.last_task_progress = None;
            return;
        };
        match task_notification_decision(
            allowed,
            progress.as_ref(),
            &mut self.last_task_progress,
            &mut self.suppressed_terminal_task,
        ) {
            Some(crate::notification::TaskNotification::Update(progress)) => {
                tray.publish_task_progress(progress)
            }
            Some(crate::notification::TaskNotification::Clear) => tray.clear_task_progress(),
            None => {}
        }
    }
    // 获取开播头像期间用户可能已切回应用或关闭提醒。重新核对有效期和分类开关，再决定显示渠道。
    fn dispatch_notice(
        &mut self,
        notice: crate::notification::Notice,
        avatar: Option<std::path::PathBuf>,
        prize_image: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.exiting
            || self.preview
            || !notice.eligible(&self.config)
            || !self.allow_red_alert(&notice)
        {
            return;
        }
        // 图片回调已归还资源槽；换号前出队的提醒不能写入新收件箱或再次派发。
        if !notice.is_current_for(&self.shared.lock().unwrap()) {
            return;
        }
        let now = Instant::now();
        self.inbox.set_account_uid(self.account_client.cached_uid());
        if self.inbox.collect(&notice, now) {
            cx.notify();
            return;
        }
        if !self.ui_suspended {
            cx.notify();
        }
        if let Some(tray) = self.tray.as_ref().filter(|_| {
            notice.channel(&self.config, self.notification_background())
                == crate::notification::Channel::System
        }) {
            if let Err((error, fallback)) =
                tray.send_event(notice, avatar, prize_image, &self.config)
            {
                let mut state = self.shared.lock().unwrap();
                state.log(format!("系统通知发送失败：{error:#}"));
                if let Some(notice) = fallback {
                    notice.defer_in_app(&mut state);
                }
            }
        } else if self.ui_suspended
            || self.native.is_some_and(NativeWindow::background)
            || self.footer.current.is_some()
        {
            notice.defer_in_app(&mut self.shared.lock().unwrap());
        } else {
            self.footer.show_notice(&notice, now);
            cx.notify();
        }
    }
    fn paged(&self) -> bool {
        !self.preview && matches!(self.page, Page::History | Page::Ended)
    }
    // 递增代次使旧查询的回调失效，无需等待后台读库结束。保留查询条件供窗口恢复或翻页时复用。
    fn clear_history(&mut self) {
        self.history_generation += 1;
        self.history_busy = false;
        self.history_slow = false;
        self.history_error = false;
        self.history_result = Default::default();
        self.history_clock = Default::default();
        self.panels.history.clear();
        self.panels.ended.clear();
    }
    fn search_history(&mut self, wins: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.paged() || self.exiting || self.ui_suspended {
            return;
        }
        let draft = self.history_search.read(cx).value();
        let search = draft.trim();
        if self.history_busy
            && self.history_query.wins == wins
            && self.history_query.search == search
        {
            return;
        }
        self.history_query.wins = wins;
        if wins {
            self.history_query.status = None;
        }
        self.history_query.search = search.to_owned();
        self.restart_history(window, cx);
    }
    // 筛选和重查必须清除旧条件的结果，不能把从第二页重查首页误认成「上一页」。
    fn restart_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history_query.page = 0;
        self.clear_history();
        self.record_scroll.top();
        self.last_record_page = None;
        self.refresh(window, cx);
        cx.notify();
    }
    // 行已交给 panels，history_result 仅保留同一次查询的汇总和页码。
    // 已有页时只在慢读显示浮动提示；操作入口仍立即检查真实的 history_busy。
    fn history_controls_busy(&self) -> bool {
        self.history_busy && self.history_result.total == 0
    }

    fn turn_history_page(&mut self, generation: u64, page: usize, cx: &mut Context<Self>) {
        let query = &self.history_query;
        if !self.paged()
            || generation != self.history_generation
            || self.history_busy
            || self.history_error
            || self.history_search.read(cx).value().trim() != query.search
            || self.history_result.page.abs_diff(page) != 1
            || page >= history_pages(self.history_result.total, query.limit)
        {
            return;
        }
        self.query_history(page, cx);
    }

    fn query_history(&mut self, page: usize, cx: &mut Context<Self>) {
        let Some(lease) = self.begin_data_read(cx, self.ui_suspended || self.history_busy) else {
            return;
        };
        self.history_query.ended = self.page == Page::Ended;
        self.history_query.limit = self.config.history_display_limit as usize;
        // 请求页只存在于后台副本；离开页面、挂起或读取失败时仍指向上次实际看到的页。
        let mut query = self.history_query.clone();
        let turning = page != query.page;
        query.page = page;
        let has_page = self.history_result.total > 0;
        let generation = self.history_generation;
        let revision = self.last_records_revision;
        self.history_busy = true;
        self.history_error = false;
        let mut reader = std::mem::take(&mut self.history_reader);
        let task = cx.background_executor().spawn(async move {
            let result = reader.page(&store::dir(), &query, crate::model::now());
            data_reads::Completion {
                reader,
                result,
                lease,
            }
        });
        cx.spawn(async move |weak, cx| {
            let completed = await_page(task, has_page, cx, |cx| {
                let _ = weak.update(cx, |ui, cx| {
                    if ui.history_generation == generation && ui.history_busy {
                        ui.history_slow = true;
                        cx.notify();
                    }
                });
            })
            .await;
            let _ = weak.update(cx, |ui, cx| {
                // 旧页面的回调不能清除新查询的忙碌标记。成功回包是一个一致的数据库快照：
                // 即使等待期间账本又更新，也先显示这页，再标记为待重查，避免持续写入使页面永远被丢弃。
                let keep = completed.result.is_ok();
                let Some((result, _lease)) = completed.accept(
                    ui.history_generation == generation,
                    &mut ui.history_reader,
                    &mut ui.history_busy,
                    keep,
                ) else {
                    return;
                };
                ui.history_slow = false;
                let stale = ui.shared.lock().unwrap().records_revision != revision;
                if stale && result.is_err() && !turning {
                    ui.last_records_revision = u64::MAX;
                    ui.last_refresh = None;
                    cx.notify();
                    return;
                }
                match result {
                    Ok(mut history) => {
                        if turning {
                            ui.record_scroll.top();
                        } else {
                            ui.remember_record_position();
                        }
                        ui.history_query.page = history.page;
                        let now = crate::model::now();
                        let rows = ui
                            .history_clock
                            .load(std::mem::take(&mut history.rows), now);
                        if ui.page == Page::Ended {
                            ui.panels.ended = rows;
                        } else {
                            ui.panels.history = rows;
                        }
                        ui.history_clock.schedule(&mut ui.next_record_refresh, now);
                        ui.history_result = history;
                        if stale {
                            ui.last_records_revision = u64::MAX;
                            ui.last_refresh = None;
                        }
                    }
                    Err(error) => {
                        // 翻页失败时原查询仍然有效，可在原位置直接重试。
                        ui.history_error = !turning;
                        ui.report(Err(error), "", cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    /// 按版本及时间边界更新可见页；无变化不请求重绘，也不为非记录页构建记录行。
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui_suspended {
            return;
        }
        self.last_refresh = Some(Instant::now());
        let state = self.shared.lock().unwrap();
        let mut changed = false;
        if self.account != state.account {
            self.account.clone_from(&state.account);
            changed = true;
        }
        let mut log_position = None;
        let mut log_tail = None;
        if self.page.shows_live_logs()
            && (self.page != Page::Dashboard
                || self.ui_preferences.dashboard.logs
                || self.expanded_panel == Some(DashboardPanel::Logs))
        {
            if self.last_logs_revision != Some(state.logs.revision()) {
                log_position = Some(self.saved_log_position.take().unwrap_or_else(|| {
                    LogPosition::capture(&self.log_scroll, self.visible_logs())
                }));
                if self
                    .last_logs_revision
                    .is_some_and(|(_, layout)| layout == state.logs.revision().1)
                {
                    log_tail = self.logs.last().map(|entry| entry.id);
                }
                state
                    .logs
                    .sync_rows(&mut self.logs, self.last_logs_revision);
                self.last_logs_revision = Some(state.logs.revision());
                changed = true;
            }
        }
        let running = self.runner.is_some() || self.preview;
        let room_revision = (state.rooms_revision, running);
        let refresh_rooms = self.last_rooms_revision != Some(room_revision);
        if refresh_rooms && self.page != Page::Dashboard {
            // 切页会释放房间列表，侧栏只保留筛选后的数量。
            self.last_rooms_revision = Some(room_revision);
            let matching = self
                .config
                .rooms
                .iter()
                .copied()
                .filter(|&id| self.ui_preferences.matches_group(id));
            let count = self.ui_preferences.room_filter.count_configured(
                matching,
                &state.rooms,
                running,
                &self.ui_preferences.room_search,
            );
            changed |= self.sidebar_room_count != count;
            self.sidebar_room_count = count;
        } else if refresh_rooms {
            self.room_rows_cache = None;
            self.last_rooms_revision = Some(room_revision);
            changed |=
                crate::room_filter::sync_rooms(&mut self.rooms, &self.config.rooms, &state.rooms);
        }
        let page = match self.page {
            Page::Pending => RecordPage::Pending(self.pending_filter),
            Page::Active => RecordPage::Active,
            Page::Ended => RecordPage::Ended,
            Page::History => RecordPage::History,
            _ => RecordPage::Counts,
        };
        let now = crate::model::now();
        let paged = self.paged();
        let mut query = false;
        let revision = state.records_revision;
        // 账本只把已结束的旧记录移出内存。它们仍计入历史和已结束总数，具体行由分页查询读取。
        let archived = state.record_total.saturating_sub(state.records.len());
        // 工作台和分页查询只要计数，账本已保证身份唯一，无需克隆和排序整个工作集。
        let counts_only = paged || page == RecordPage::Counts;
        let rebuild = self.last_records_revision != revision
            || self.last_record_page != Some(page)
            || self
                .next_record_refresh
                .is_some_and(|deadline| now >= deadline);
        let counts = (counts_only && rebuild).then(|| {
            crate::lottery_display::ordered_panels(&state.records, now, 0, RecordPage::Counts)
        });
        let fresh = (!counts_only
            && self
                .record_snapshot
                .as_ref()
                .is_none_or(|s| s.revision != revision))
        .then(|| state.records.clone());
        drop(state);
        // 直播/连接状态或监控启停会改变可见房间；在释放共享锁后同步收缩批量选择，
        // 避免操作按钮仍指向当前筛选之外、无法在列表中取消的房间。
        if refresh_rooms && self.page == Page::Dashboard {
            changed |= self.prune_room_batch_selection();
        }
        if counts_only {
            self.record_snapshot = None;
        }
        // 在释放后台状态锁后筛选，滚动锚点和虚拟列表始终使用同一组可见行。
        if let Some(position) = log_position {
            if !position.at_bottom {
                self.log_following = false;
            }
            if matches!(self.page, Page::LogCenter | Page::LogNetwork) {
                self.log_center
                    .update_live_rows(self.page, &self.logs, log_tail);
            }
            position.restore(
                &self.log_scroll,
                self.visible_logs(),
                self.log_following,
                &self.config,
            );
        }
        if let Some(rows) = fresh {
            let mut snapshot = crate::lottery_display::RecordSnapshot::new(revision, rows);
            if self.ui_preferences.soon_first && matches!(self.page, Page::Pending | Page::Active) {
                snapshot.soon_first();
            }
            self.record_snapshot = Some(snapshot);
        }
        if rebuild {
            let (mut panels, next_refresh) = counts.unwrap_or_else(|| {
                self.record_snapshot.as_ref().unwrap().panels(
                    now,
                    self.config.history_display_limit as usize,
                    page,
                )
            });
            // 在锁外构造记录行期间后台仍能更新账本。版本变化时只保留本轮已同步的账号、房间和日志。
            let state = self.shared.lock().unwrap();
            if state.records_revision != revision {
                drop(state);
                self.last_refresh = None;
                if changed {
                    cx.notify();
                }
                return;
            }
            drop(state);
            panels.history_count += archived;
            panels.ended_count += archived;
            query = paged
                && (self.last_records_revision != revision
                    || self.last_record_page != Some(page)
                    || (self.page == Page::Ended && panels.ended_count != self.panels.ended_count));
            self.last_records_revision = revision;
            self.last_record_page = Some(page);
            self.next_record_refresh = next_refresh;
            if paged {
                // 查询回包前保留现有页。分组计数独立刷新，计时无需重排或重置滚动位置。
                let rows = if self.page == Page::Ended {
                    &mut self.panels.ended
                } else {
                    &mut self.panels.history
                };
                changed |= self.history_clock.tick(rows, now);
                self.history_clock
                    .schedule(&mut self.next_record_refresh, now);
                changed |= (
                    self.panels.pending_count,
                    self.panels.skipped_count,
                    self.panels.active_count,
                    self.panels.ended_count,
                    self.panels.history_count,
                ) != (
                    panels.pending_count,
                    panels.skipped_count,
                    panels.active_count,
                    panels.ended_count,
                    panels.history_count,
                );
                panels.history = std::mem::take(&mut self.panels.history);
                panels.ended = std::mem::take(&mut self.panels.ended);
                self.panels = panels;
            } else if self.panels != panels {
                self.remember_record_position();
                self.panels = panels;
                changed = true;
            }
        }
        query |= paged
            && !self.history_busy
            && !self.history_error
            && self.history_result.next_day.is_some_and(|at| now >= at);
        if query {
            if self.history_busy {
                self.last_records_revision = u64::MAX;
            } else {
                self.query_history(self.history_query.page, cx);
            }
        }
        if changed {
            cx.notify();
        }
        let _ = window;
    }
}

/// 决定本轮应向托盘投递的任务通知。
/// 前台/禁用/预览/退出（`allowed=false`）时只撤回已展示任务；遇到终态批次记录其稳定 ID，
/// 稍后切回后台也不补发过期完成通知。新批次会清除旧抑制并允许重新展示。
fn task_notification_decision(
    allowed: bool,
    current: Option<&crate::notification::TaskProgress>,
    last: &mut Option<crate::notification::TaskProgress>,
    suppressed_terminal: &mut Option<u64>,
) -> Option<crate::notification::TaskNotification> {
    use crate::notification::{TaskNotification, TaskPhase};
    match (allowed, current) {
        (true, Some(progress)) => {
            if suppressed_terminal.as_ref() == Some(&progress.batch_id) {
                return None;
            }
            if *suppressed_terminal != Some(progress.batch_id) {
                *suppressed_terminal = None;
            }
            if last.as_ref() != Some(progress) {
                *last = Some(progress.clone());
                Some(TaskNotification::Update(progress.clone()))
            } else {
                None
            }
        }
        (true, None) => last.take().map(|_| TaskNotification::Clear),
        (false, Some(progress)) => {
            if matches!(
                progress.phase,
                TaskPhase::Completed | TaskPhase::Stopped | TaskPhase::Failed
            ) {
                *suppressed_terminal = Some(progress.batch_id);
            } else {
                // 运行中/暂停的任务未被抑制：回后台后应重新展示当前进度。
                *suppressed_terminal = None;
            }
            last.take().map(|_| TaskNotification::Clear)
        }
        (false, None) => last.take().map(|_| TaskNotification::Clear),
    }
}

fn save_error(error: anyhow::Error, rollback: Result<()>) -> anyhow::Error {
    match rollback {
        Ok(()) => error,
        Err(restore) => error.context(format!(
            "保存配置失败，恢复 Windows 开机启动项也失败（{restore:#}），原保存错误"
        )),
    }
}

fn config_json(config: &Config) -> String {
    serde_json::to_string_pretty(config).unwrap_or_else(|_| "{}".into())
}
/// 交给 Windows Shell 打开内部构造的直播间 URL 或数据目录，不经命令解释器拼接命令。
fn open_target(target: &str) -> Result<()> {
    ensure!(!target.contains('\0'), "打开目标包含无效字符");
    let target: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    let result = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    ensure!(
        result as isize > 32,
        "系统打开失败（错误码 {}）",
        result as isize
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{log_row_height, Config, IdleReclaim, LedgerRestore, LogEntry, LogPosition, View};
    use gpui_kit::{px, ListAlignment, ListOffset, ListState};
    use std::time::{Duration, Instant};

    fn task_progress(
        batch_id: u64,
        phase: crate::notification::TaskPhase,
        done: u64,
    ) -> crate::notification::TaskProgress {
        crate::notification::TaskProgress {
            batch_id,
            kind: crate::notification::TaskKind::Like,
            phase,
            done,
            total: Some(3),
            partial_plan: None,
            title: "批量点赞".into(),
            status: format!("已处理 {done} 位主播"),
        }
    }

    #[test]
    fn foreground_finished_tasks_are_not_republished_after_switching_background() {
        use super::task_notification_decision;
        use crate::notification::{TaskNotification, TaskPhase};
        let running = task_progress(1, TaskPhase::Running, 0);
        let finished = task_progress(1, TaskPhase::Completed, 3);
        let mut last = None;
        let mut suppressed = None;
        // 后台运行：首次展示，稳定状态不重复提交。
        assert_eq!(
            task_notification_decision(true, Some(&running), &mut last, &mut suppressed),
            Some(TaskNotification::Update(running.clone()))
        );
        assert_eq!(
            task_notification_decision(true, Some(&running), &mut last, &mut suppressed),
            None
        );
        // 前台完成：先撤回已展示任务，并记录终态抑制。
        assert_eq!(
            task_notification_decision(false, Some(&finished), &mut last, &mut suppressed),
            Some(TaskNotification::Clear)
        );
        assert_eq!(last, None);
        assert_eq!(suppressed, Some(1));
        // 切回后台：同批完成不补发。
        assert_eq!(
            task_notification_decision(true, Some(&finished), &mut last, &mut suppressed),
            None
        );
        assert_eq!(suppressed, Some(1));
        // 新批次清除抑制并可重新展示。
        let next = task_progress(2, TaskPhase::Preparing, 0);
        assert_eq!(
            task_notification_decision(true, Some(&next), &mut last, &mut suppressed),
            Some(TaskNotification::Update(next))
        );
        assert_eq!(suppressed, None);
    }

    #[test]
    fn disabled_or_foreground_running_task_withdraws_then_reshows_progress() {
        use super::task_notification_decision;
        use crate::notification::{TaskNotification, TaskPhase};
        let paused = task_progress(3, TaskPhase::Paused, 1);
        let mut last = Some(task_progress(3, TaskPhase::Running, 1));
        let mut suppressed = None;
        // 运行中任务回到前台：撤回展示，但不再抑制后续后台更新。
        assert_eq!(
            task_notification_decision(false, Some(&paused), &mut last, &mut suppressed),
            Some(TaskNotification::Clear)
        );
        assert_eq!(
            (last.as_ref().map(|p| p.batch_id), suppressed),
            (None, None)
        );
        let resumed = task_progress(3, TaskPhase::Running, 2);
        assert_eq!(
            task_notification_decision(true, Some(&resumed), &mut last, &mut suppressed),
            Some(TaskNotification::Update(resumed))
        );
        // 已展示的运行中任务进入终态：撤回已展示通知并抑制同批终态。
        let failed = task_progress(3, TaskPhase::Failed, 2);
        assert_eq!(
            task_notification_decision(false, Some(&failed), &mut last, &mut suppressed),
            Some(TaskNotification::Clear),
            "已展示的运行中通知必须随终态撤回"
        );
        assert_eq!(last, None);
        assert_eq!(suppressed, Some(3));
        // 从未展示过的终态不产生通知，只记录抑制。
        let mut last = None;
        let terminal = task_progress(4, TaskPhase::Completed, 4);
        assert_eq!(
            task_notification_decision(false, Some(&terminal), &mut last, &mut suppressed),
            None
        );
        assert_eq!(suppressed, Some(4));
        // 无任务时撤回已展示通知。
        last = Some(task_progress(3, TaskPhase::Running, 2));
        assert_eq!(
            task_notification_decision(false, None, &mut last, &mut suppressed),
            Some(TaskNotification::Clear)
        );
        assert_eq!(last, None);
    }

    #[test]
    fn preference_write_retries_with_capped_backoff_and_resets_after_success() {
        let mut write = super::PreferenceWrite::default();
        let mut now = Instant::now();
        write
            .flush(now, false, || panic!("未修改时不应写入"))
            .unwrap();
        write.dirty = true;
        for seconds in [5, 10, 20, 40, 60, 60] {
            let error = write
                .flush(now, false, || anyhow::bail!("磁盘已满"))
                .unwrap_err();
            assert_eq!(error.to_string(), "磁盘已满");
            assert!(write.dirty);
            now += Duration::from_secs(seconds);
            assert_eq!(write.retry_at, Some(now));
            write
                .flush(now - Duration::from_millis(1), false, || {
                    panic!("退避中不应重试")
                })
                .unwrap();
        }
        write.flush(now, false, || Ok(())).unwrap();
        assert!(!write.dirty && write.retry_at.is_none());
        write.dirty = true;
        assert!(write
            .flush(now, false, || anyhow::bail!("再次失败"))
            .is_err());
        assert_eq!(write.retry_at, Some(now + Duration::from_secs(5)));
    }

    #[test]
    fn preference_write_flushes_latest_changes_on_exit_during_backoff() {
        let now = Instant::now();
        let mut write = super::PreferenceWrite {
            dirty: true,
            ..Default::default()
        };
        let mut prefs = super::Preferences::default();
        assert!(write
            .flush(now, false, || anyhow::bail!("临时文件占用"))
            .is_err());
        prefs.room_search = "最新筛选".into();
        write.dirty = true;
        write
            .flush(now, false, || panic!("新输入不应绕过退避"))
            .unwrap();
        let mut saved = None;
        write
            .flush(now, true, || {
                saved = Some(prefs.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(saved, Some(prefs));
        assert!(!write.dirty);
        write
            .flush(now, true, || panic!("保存成功后不重复补写"))
            .unwrap();
    }

    #[test]
    fn removed_live_request_cannot_finish_after_room_is_readded() {
        let old = std::rc::Rc::new(12);
        let mut pending: Vec<std::rc::Rc<u64>> = Vec::new();
        assert!(!super::finish_live_request(&mut pending, &old));
        let new = std::rc::Rc::new(12);
        pending.push(new.clone());
        assert!(!super::finish_live_request(&mut pending, &old));
        assert!(super::finish_live_request(&mut pending, &new));
        assert!(pending.is_empty());
    }

    #[test]
    fn startup_monitor_requires_successful_restore_and_runs_once() {
        let config = Config {
            rooms: vec![42],
            ..Default::default()
        };
        let mut restore = LedgerRestore::new(false, &config);
        assert!(restore.pending());
        assert!(restore.finish(true));
        assert!(!restore.pending());
        assert!(!restore.finish(true));

        let mut failed = LedgerRestore::new(false, &config);
        assert!(!failed.finish(false));
        assert!(!failed.pending());
        assert!(!LedgerRestore::new(false, &Config::default()).finish(true));
        let mut preview = LedgerRestore::new(true, &config);
        assert!(!preview.pending());
        assert!(!preview.finish(true));
    }

    #[test]
    fn disabled_auto_start_still_restores_records_and_allows_manual_start() {
        let mut config = Config {
            rooms: vec![42],
            auto_start_monitor: false,
            ..Default::default()
        };
        let mut restore = LedgerRestore::new(false, &config);
        assert!(restore.pending());
        assert!(!restore.finish(true));
        assert!(!restore.pending());

        config.auto_start_monitor = true;
        assert!(!restore.finish(true));
        assert!(LedgerRestore::new(false, &config).finish(true));
    }

    #[test]
    fn pause_during_restore_cancels_only_automatic_start() {
        let config = Config {
            rooms: vec![42],
            ..Default::default()
        };
        let mut restore = LedgerRestore::new(false, &config);
        restore.cancel_auto_start();
        assert!(restore.pending());
        assert!(!restore.finish(true));
        assert!(!restore.pending());
        restore.cancel_auto_start();
        assert!(!restore.pending());
    }

    #[test]
    fn failed_config_save_retains_both_causes() {
        let error = super::save_error(
            anyhow::anyhow!("磁盘已满"),
            Err(anyhow::anyhow!("注册表拒绝访问")),
        );
        let message = format!("{error:#}");
        assert!(message.contains("磁盘已满") && message.contains("注册表拒绝访问"));
        assert_eq!(
            super::save_error(anyhow::anyhow!("保存失败"), Ok(())).to_string(),
            "保存失败"
        );
    }

    #[test]
    fn data_directory_gate_blocks_restore_for_every_occupant_and_allows_only_when_idle() {
        use super::DataDirectoryGate;

        let idle = DataDirectoryGate::default();
        assert!(!idle.blocks_restore());
        assert!(!idle.blocks_exit());
        assert!(!idle.restore_pending());
        assert!(!idle.restore_pending_or_busy());
        assert!(!idle.restore_busy());
        assert!(!idle.backup_controls_blocked());

        let occupants = [
            (
                "runner",
                DataDirectoryGate {
                    runner: true,
                    ..Default::default()
                },
            ),
            (
                "medal",
                DataDirectoryGate {
                    medal: true,
                    ..Default::default()
                },
            ),
            (
                "history_read",
                DataDirectoryGate {
                    history_read: true,
                    ..Default::default()
                },
            ),
            (
                "active_reads",
                DataDirectoryGate {
                    active_reads: 1,
                    ..Default::default()
                },
            ),
            (
                "history_export",
                DataDirectoryGate {
                    history_export: true,
                    ..Default::default()
                },
            ),
            (
                "log_center",
                DataDirectoryGate {
                    log_center: true,
                    ..Default::default()
                },
            ),
            (
                "claim_save",
                DataDirectoryGate {
                    claim_save: true,
                    ..Default::default()
                },
            ),
            (
                "backup",
                DataDirectoryGate {
                    backup: true,
                    ..Default::default()
                },
            ),
        ];
        for (name, gate) in occupants {
            assert!(gate.blocks_restore(), "{name} 必须阻止数据库替换");
        }

        let all_busy = DataDirectoryGate {
            active_reads: 1,
            runner: true,
            medal: true,
            history_read: true,
            history_export: true,
            log_center: true,
            claim_save: true,
            backup: true,
            restore_pending: false,
            restore_busy: false,
        };
        assert!(all_busy.blocks_restore());
        // 恢复自身进行中不算外部占用：否则恢复协调器永远等不到空闲。
        let restoring = DataDirectoryGate {
            restore_pending: true,
            restore_busy: true,
            ..Default::default()
        };
        assert!(!restoring.blocks_restore());
    }

    #[test]
    fn data_directory_gate_preserves_original_guard_semantics() {
        use super::DataDirectoryGate;

        let pending = DataDirectoryGate {
            restore_pending: true,
            ..Default::default()
        };
        assert!(pending.restore_pending());
        assert!(pending.restore_pending_or_busy());
        assert!(!pending.restore_busy());
        assert!(pending.backup_controls_blocked());
        assert!(pending.blocks_exit());
        assert!(!pending.blocks_restore());

        let busy = DataDirectoryGate {
            restore_busy: true,
            ..Default::default()
        };
        assert!(!busy.restore_pending());
        assert!(busy.restore_pending_or_busy());
        assert!(busy.restore_busy());
        assert!(busy.backup_controls_blocked());
        assert!(!busy.blocks_restore());
        assert!(!busy.blocks_exit());

        let backup = DataDirectoryGate {
            backup: true,
            ..Default::default()
        };
        assert!(backup.backup_controls_blocked());
        assert!(backup.blocks_restore());
        assert!(backup.blocks_exit());
        assert!(!backup.restore_pending());
        assert!(!backup.restore_pending_or_busy());

        let history_read = DataDirectoryGate {
            history_read: true,
            ..Default::default()
        };
        assert!(history_read.blocks_restore());
        assert!(!history_read.blocks_exit(), "只读历史查询不阻止退出");
        assert!(!history_read.backup_controls_blocked());
        assert!(!history_read.restore_pending());

        let history_export = DataDirectoryGate {
            history_export: true,
            ..Default::default()
        };
        assert!(history_export.blocks_restore());
        assert!(history_export.blocks_exit());
        assert!(!history_export.backup_controls_blocked());

        let reads = super::data_reads::Reads::default();
        let first = reads.acquire();
        let second = reads.acquire();
        let gate = || DataDirectoryGate {
            active_reads: reads.active(),
            history_read: false,
            ..Default::default()
        };
        assert!(
            gate().blocks_restore(),
            "切页清掉展示 busy 后仍有真实读任务"
        );
        assert!(!gate().blocks_exit(), "真实只读任务不增加退出等待范围");
        drop(first);
        assert!(gate().blocks_restore());
        drop(second);
        assert!(!gate().blocks_restore());
    }

    #[test]
    fn reclaim_runs_once_per_continuous_suspension() {
        let mut reclaim = IdleReclaim::default();
        let start = Instant::now();
        assert!(!reclaim.take_due(start));
        reclaim.visibility_changed(true, start);
        assert!(!reclaim.take_due(start + Duration::from_millis(1999)));
        assert!(reclaim.take_due(start + Duration::from_secs(2)));
        assert!(!reclaim.take_due(start + Duration::from_secs(60)));
        reclaim.visibility_changed(false, start + Duration::from_secs(61));
        reclaim.visibility_changed(true, start + Duration::from_secs(62));
        assert!(reclaim.take_due(start + Duration::from_secs(65)));
    }

    #[test]
    fn restoring_cancels_pending_reclaim_even_on_the_deadline() {
        let mut reclaim = IdleReclaim::default();
        let start = Instant::now();
        for seconds in [1, 2] {
            reclaim.visibility_changed(true, start);
            reclaim.visibility_changed(false, start + Duration::from_secs(seconds));
            assert!(!reclaim.take_due(start + Duration::from_secs(5)));
        }
    }

    fn sample_logs() -> Vec<LogEntry> {
        let mut view = View::default();
        for i in 0..20 {
            view.log(format!("第 {i} 条\n第二行"));
        }
        view.logs.iter().cloned().collect()
    }

    #[test]
    fn reading_position_survives_suspension_and_middle_eviction() {
        let mut rows = sample_logs();
        let cfg = Config::default();
        let scroll = ListState::new(0, ListAlignment::Top, px(60.));
        scroll.reset_with_uniform_height(rows.len(), log_row_height(&cfg));
        scroll.scroll_to(ListOffset {
            item_ix: 7,
            offset_in_item: px(16.),
        });
        let position = LogPosition::capture(&scroll, &rows);
        scroll.reset(0);
        rows.remove(3);
        position.restore(&scroll, &rows, cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.item_count(), rows.len());
        assert_eq!(
            scroll.logical_scroll_top(),
            ListOffset {
                item_ix: 6,
                offset_in_item: px(16.)
            }
        );

        let position = LogPosition::capture(&scroll, &rows);
        rows.remove(6);
        position.restore(&scroll, &rows, cfg.log_auto_scroll, &cfg);
        assert_eq!(
            scroll.logical_scroll_top(),
            ListOffset {
                item_ix: 6,
                offset_in_item: px(0.)
            }
        );
    }

    #[test]
    fn dashboard_shortcuts_target_rooms_logs_and_current_panel() {
        use super::DashboardPanel::{self, Logs, Rooms};
        let plain = super::Modifiers::default();
        let logs = super::Modifiers {
            control: true,
            alt: true,
            ..plain
        };
        let rooms = super::Modifiers {
            shift: true,
            ..logs
        };
        for current in [None, Some(Rooms), Some(Logs)] {
            assert_eq!(
                DashboardPanel::shortcut("enter", rooms, current),
                Some(Rooms)
            );
            assert_eq!(DashboardPanel::shortcut("enter", logs, current), Some(Logs));
            assert_eq!(DashboardPanel::shortcut("escape", plain, current), current);
            assert_eq!(DashboardPanel::shortcut("enter", plain, current), None);
        }
    }

    #[test]
    fn log_follow_respects_setting_and_empty_list() {
        let rows = sample_logs();
        let mut cfg = Config::default();
        let scroll = ListState::new(0, ListAlignment::Top, px(60.));
        LogPosition::capture(&scroll, &[]).restore(&scroll, &rows, cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.logical_scroll_top().item_ix, rows.len());
        LogPosition::capture(&scroll, &rows).restore(&scroll, &[], cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.item_count(), 0);
        cfg.log_auto_scroll = false;
        LogPosition::capture(&scroll, &[]).restore(&scroll, &rows, cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.logical_scroll_top(), ListOffset::default());
    }
}
