//! 独立的 GPUI 勋章页，管理账号接口、选择草稿、任务句柄及头像展示资源。
//!
//! 父窗口负责导航和退出。隐藏页面时释放展示快照和头像资源，后台批次与本地保存继续执行。
//! 重新显示时从共享状态恢复界面，是否需要向平台刷新勋章墙则由进页入口单独判断。
//! 交互先基于界面快照核对账号和版本，再修改共享草稿或启动任务；本地设置采用先写盘、后合并的发布流程。
use crate::{
    account::Account,
    medal::{self, Action, Filter, Medal, MedalRunner, MedalState, SharedMedals, TaskTargets},
    medal_avatar::{self, AvatarCache, AvatarSource},
    model::Shared,
    ui_layout::{self, MedalFilters, Palette as Colors, ViewMode},
};
use anyhow::{ensure, Result};
use gpui_kit::{
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        ActiveTheme, Disableable, Icon, Sizable,
    },
    prelude::*,
    *,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

#[path = "medal_selection.rs"]
mod medal_selection;
use ui_layout::TaskScope;

/// 工作线程与面板通过 state 交换批次状态。绘制时读取界面持有的 view，避免每生成一行都锁住整面墙。
/// 搜索和弹幕输入实体独立于展示快照，切页后仍保留输入内容。
pub struct MedalPanel {
    state: SharedMedals,
    view: MedalState,
    logs: Shared,
    account: Rc<Account>,
    runner: Option<MedalRunner>,
    // 回收工作线程和普通切页不清空日志；新批次或账号重置时替换。
    batch_log: Option<medal::BatchLog>,
    saving: Option<CacheSave>,
    room_lookup: Option<RoomLookup>,
    rooms_dirty: bool,
    times_dirty: bool,
    times_retry_at: u64,
    monitor_revision: u64,
    last_refresh_attempt: Option<u64>,
    preview: bool,
    room_opener: crate::room_open::RoomOpener,
    closing: bool,
    restore_busy: bool,
    filter: Filter,
    monitor_filter: MonitorFilter,
    activity_filter: ActivityFilter,
    monitored: MonitoredRooms,
    activity: Rc<crate::room_activity::ActivityIndex>,
    activity_revision: u64,
    task_scope: TaskScope,
    selection: medal_selection::WallSelection,
    view_mode: ViewMode,
    show_task_details: bool,
    hide_completed_task_progress: bool,
    feed_hovered: Cell<Option<u64>>,
    pub(crate) detail_focus: crate::ui::DetailFocus,
    search: Entity<InputState>,
    search_cache: RefCell<SearchCache>,
    message: Entity<InputState>,
    danmaku_offline: Entity<InputState>,
    scroll: crate::ui_scroll::LazyRows,
    avatars: Option<AvatarCache>,
    wall_updates: Option<Task<()>>,
    // 按主播和规范化后的完整地址过滤迟到结果。文件路径和界面图片缓存只在页面可见时保留。
    avatar_sources: HashMap<u64, AvatarSource>,
    avatar_paths: HashMap<AvatarSource, PathBuf>,
    preview_avatars: HashMap<u64, Arc<Image>>,
    layout: Option<(Pixels, Pixels)>,
    image_cache: Entity<RetainAllImageCache>,
    suspended: bool,
    // 即便 revision 恰好相同，恢复页面后也必须重新核对快照及图片。
    snapshot_valid: bool,
    message_uid: u64,
    message_pending: bool,
    avatar_retry: bool,
    avatar_start_failed: bool,
    _subscriptions: Vec<Subscription>,
}
pub struct ViewModeChanged(pub ViewMode);
impl EventEmitter<ViewModeChanged> for MedalPanel {}
impl EventEmitter<MedalFilters> for MedalPanel {}
/// 请求父窗口打开主播详情；房间号只取当前勋章墙项的规范值，未知时为 0。
pub struct OpenRoomDetail {
    pub uid: u64,
    pub anchor: u64,
    pub room: u64,
}
impl EventEmitter<OpenRoomDetail> for MedalPanel {}

#[cfg(test)]
thread_local! {
    pub(crate) static DETAIL_TEST_BOUNDS: RefCell<HashMap<&'static str, Vec<Bounds<Pixels>>>> = RefCell::new(HashMap::new());
    pub(crate) static CHECKBOX_TEST_BOUNDS: RefCell<HashMap<u64, Bounds<Pixels>>> = RefCell::new(HashMap::new());
    pub(crate) static DETAIL_TEST_EVENTS: RefCell<Vec<(u64, u64, u64)>> = const { RefCell::new(Vec::new()) };
    static FEED_TEST_BOUNDS: RefCell<HashMap<u64, Bounds<Pixels>>> = RefCell::new(HashMap::new());
    static FEED_TEST_VALUES: RefCell<HashMap<u64, (String, f32)>> = RefCell::new(HashMap::new());
    pub(crate) static TIMER_TEST_STATUS: RefCell<Option<String>> = const { RefCell::new(None) };
}

// 各保存动作只拥有对应字段；写盘结果返回时按动作合并，避免用旧副本替换整份实时状态。
#[derive(Clone, Copy)]
enum CacheChange {
    Selection,
    Options { auto_like: bool, sync_details: bool },
    Danmaku { enabled: bool, offline_seconds: u64 },
    DisableDanmaku,
    ClearObservations,
    RoomLinks,
    StreamTimes,
}

// 点击房间触发的一次异步查询，保留发起账号与主播身份；切页或后续点击可丢弃接收端。
struct RoomLookup {
    uid: u64,
    anchor: u64,
    reply: std::sync::mpsc::Receiver<Result<u64>>,
}

// 保存期间 busy 保持为真，接收端回收完成后才允许新批次或下一次设置写入。
struct CacheSave {
    change: CacheChange,
    reply: std::sync::mpsc::Receiver<Result<MedalState>>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MonitorFilter {
    #[default]
    All,
    Added,
    Missing,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ActivityFilter {
    #[default]
    All,
    Active,
    Red,
    Anchor,
    UnjoinedRed,
    Soon,
    JoinedToday,
    WonToday,
    Incomplete,
}

impl ActivityFilter {
    fn matches(
        self,
        medal: &Medal,
        activity: Option<&crate::room_activity::RoomActivity>,
        day: u64,
        now: u64,
    ) -> bool {
        match self {
            Self::All => true,
            Self::Active => activity.is_some_and(|a| a.red > 0 || a.anchor > 0),
            Self::Red => activity.is_some_and(|a| a.red > 0),
            Self::Anchor => activity.is_some_and(|a| a.anchor > 0),
            Self::UnjoinedRed => activity.is_some_and(|a| a.unjoined_red > 0),
            Self::Soon => activity.is_some_and(|a| a.next_end > now && a.next_end - now <= 60),
            Self::JoinedToday => activity.is_some_and(|a| a.joined_today > 0),
            Self::WonToday => activity.is_some_and(|a| a.wins_today > 0),
            Self::Incomplete => {
                medal.task_day == day
                    && medal.detail_verified
                    && [&medal.tasks.like, &medal.tasks.watch, &medal.tasks.danmaku]
                        .into_iter()
                        .flatten()
                        .any(|p| !p.done)
            }
        }
    }
}

#[derive(Default)]
struct MonitoredRooms {
    sources: Vec<u64>,
    identities: Vec<(u64, u64, u64)>,
    anchors: HashSet<u64>,
    unresolved: HashMap<u64, usize>,
    canonical: HashMap<u64, u64>,
    owners: HashMap<u64, u64>,
    aliases: HashMap<u64, u64>,
    duplicate_links: HashSet<u64>,
}

impl MonitoredRooms {
    fn sync_identities(&mut self, rooms: &[u64], snapshots: &[crate::model::RoomSnapshot]) -> bool {
        // 标题、开播状态等频繁变化，不参与配置身份比较。
        let identities = snapshots.iter().map(|s| (s.source, s.id, s.anchor));
        if self.sources == rooms && self.identities.iter().copied().eq(identities.clone()) {
            return false;
        }
        rooms.clone_into(&mut self.sources);
        self.identities.clear();
        self.identities.extend(identities);
        true
    }

    fn rebuild(&mut self, medals: &[Medal]) {
        let configured: HashSet<_> = self.sources.iter().copied().filter(|&id| id != 0).collect();
        self.anchors.clear();
        self.canonical.clear();
        self.owners.clear();
        self.aliases.clear();
        self.unresolved.clear();
        self.unresolved.extend(configured.iter().map(|&id| (id, 0)));
        for &(source, id, anchor) in &self.identities {
            if configured.contains(&source) && id != 0 {
                self.unresolved.insert(id, 0);
                Self::unique_mapping(&mut self.aliases, source, id);
                if anchor != 0 {
                    Self::unique_mapping(&mut self.canonical, anchor, id);
                    Self::unique_mapping(&mut self.owners, id, anchor);
                }
            }
        }
        // 已确认主播的短号和规范号都不能再按数字匹配另一位主播。
        for &(source, id, anchor) in &self.identities {
            if configured.contains(&source) && anchor != 0 {
                self.anchors.insert(anchor);
                self.unresolved.remove(&source);
                self.unresolved.remove(&id);
            }
        }
        self.count_links(medals);
    }

    // 仅在配置身份或墙行变化时统计。缓存房号可能被重用，无法唯一定位时不打标。
    fn count_links(&mut self, medals: &[Medal]) {
        self.duplicate_links.clear();
        let mut seen = HashSet::new();
        for count in self.unresolved.values_mut() {
            *count = 0;
        }
        for medal in medals {
            let room = medal.link_room();
            let normalized = self.aliases.get(&room).copied().unwrap_or(room);
            if normalized != 0 && !seen.insert(normalized) { self.duplicate_links.insert(normalized); }
            if let Some(count) = self.unresolved.get_mut(&medal.link_room()) {
                *count += 1;
            }
        }
    }

    fn contains(&self, medal: &Medal) -> bool {
        self.anchors.contains(&medal.anchor) || self.unresolved.get(&medal.link_room()) == Some(&1)
    }

    fn unique_mapping(map: &mut HashMap<u64, u64>, key: u64, value: u64) {
        map.entry(key).and_modify(|old| if *old != value { *old = 0; }).or_insert(value);
    }

    fn activity_room(&self, medal: &Medal) -> Option<u64> {
        let link = medal.link_room();
        let room = self.canonical.get(&medal.anchor).copied()
            .unwrap_or_else(|| self.aliases.get(&link).copied().unwrap_or(link));
        if room == 0 || medal.anchor == 0 { return None; }
        match self.owners.get(&room) {
            Some(&owner) => (owner == medal.anchor).then_some(room),
            None => (!self.duplicate_links.contains(&room)).then_some(room),
        }
    }
}

fn linked_row(medals: &[Medal], anchor: u64, room: u64) -> Option<&Medal> {
    if anchor != 0 {
        medals.iter().find(|m| m.anchor == anchor)
    } else {
        let mut matches = medals.iter().filter(|m| room != 0 && m.link_room() == room);
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }
}

// 名称、勋章、房间号和 UID 独立匹配，不能让搜索词跨字段命中。无搜索词时不构建索引。
#[derive(Default)]
struct SearchCache {
    fields: Vec<[String; 4]>,
    query: String,
    key: Option<(Filter, u64, u64, MonitorFilter, ActivityFilter, u64)>,
    visible: Rc<Vec<usize>>,
    #[cfg(test)]
    indexed_rows: usize,
}

impl SearchCache {
    #[cfg(test)]
    fn visible(
        &mut self,
        view: &MedalState,
        filter: Filter,
        day: u64,
        query: &str,
    ) -> Rc<Vec<usize>> {
        self.filtered(
            view,
            filter,
            day,
            query,
            MonitorFilter::All,
            &MonitoredRooms::default(),
        )
    }

    #[cfg(test)]
    fn filtered(
        &mut self,
        view: &MedalState,
        filter: Filter,
        day: u64,
        query: &str,
        monitor: MonitorFilter,
        rooms: &MonitoredRooms,
    ) -> Rc<Vec<usize>> {
        self.filtered_activity(
            view,
            filter,
            day,
            query,
            monitor,
            rooms,
            ActivityFilter::All,
            0,
            &crate::room_activity::ActivityIndex::default(),
        )
    }

    fn filtered_activity(
        &mut self,
        view: &MedalState,
        filter: Filter,
        day: u64,
        query: &str,
        monitor: MonitorFilter,
        rooms: &MonitoredRooms,
        activity_filter: ActivityFilter,
        activity_revision: u64,
        activity: &crate::room_activity::ActivityIndex,
    ) -> Rc<Vec<usize>> {
        let query = query.trim();
        let now = crate::model::now();
        let revision = if filter == Filter::Selected {
            view.revision
        } else {
            view.rows_revision
        };
        let activity_revision = if matches!(
            activity_filter,
            ActivityFilter::All | ActivityFilter::Incomplete
        ) {
            0
        } else {
            activity_revision
        };
        let key = (
            filter,
            day,
            revision,
            monitor,
            activity_filter,
            activity_revision,
        );
        if self.key == Some(key) && self.query == query {
            return self.visible.clone();
        }
        let needle = query.to_lowercase();
        let exact = needle
            .strip_prefix("uid:")
            .and_then(|id| id.parse::<u64>().ok());
        if exact.is_none() && !query.is_empty() && self.fields.is_empty() {
            self.fields = view
                .medals
                .iter()
                .map(|row| {
                    let room = row.link_room();
                    [
                        row.name.to_lowercase(),
                        row.medal_name.to_lowercase(),
                        if room == 0 {
                            String::new()
                        } else {
                            room.to_string()
                        },
                        row.anchor.to_string(),
                    ]
                })
                .collect();
            #[cfg(test)]
            {
                self.indexed_rows += self.fields.len();
            }
        }
        self.visible = Rc::new(
            view.medals
                .iter()
                .enumerate()
                .filter_map(|(index, row)| {
                    let matches_activity = activity_filter == ActivityFilter::All || activity_filter.matches(row,
                        rooms.activity_room(row).and_then(|room| activity.get(room)), day, now);
                    (filter.matches(row, &view.selected, day)
                        && matches_activity
                        && (monitor == MonitorFilter::All
                            || rooms.contains(row) == (monitor == MonitorFilter::Added))
                        && exact.map_or_else(
                            || {
                                needle.is_empty()
                                    || self.fields[index]
                                        .iter()
                                        .any(|field| field.contains(&needle))
                            },
                            |id| row.anchor == id,
                        ))
                    .then_some(index)
                })
                .collect(),
        );
        self.key = Some(key);
        query.clone_into(&mut self.query);
        self.visible.clone()
    }
}

#[derive(Clone, Copy)]
enum TaskProgressKind {
    Like,
    Watch,
    Danmaku,
}

fn hide_completed_task_progress(
    kind: TaskProgressKind,
    progress: Option<&medal::Progress>,
    enabled: bool,
) -> bool {
    enabled && !matches!(kind, TaskProgressKind::Watch) && progress.is_some_and(|task| task.done)
}

// 状态文本变化只走 Progress；只有来源变化才要求重建头像索引，普通任务进度无需重载头像。
#[derive(Debug, PartialEq, Eq)]
enum SnapshotUpdate {
    Unchanged,
    Progress,
    Wall { avatars_changed: bool },
}

fn sync_snapshot(
    shared: &SharedMedals,
    view: &mut MedalState,
    valid: bool,
    search: &mut SearchCache,
) -> SnapshotUpdate {
    sync_snapshot_at(shared, view, valid, search, std::time::Instant::now())
}

fn sync_snapshot_at(
    shared: &SharedMedals,
    view: &mut MedalState,
    valid: bool,
    search: &mut SearchCache,
    at: std::time::Instant,
) -> SnapshotUpdate {
    let state = shared.lock().unwrap();
    let timer = state.batch_timer.sample(at);
    let reset = !valid || state.uid != view.uid;
    if reset {
        let mut next = state.clone();
        next.batch_timer = timer;
        drop(state);
        *search = SearchCache::default();
        *view = next;
        return SnapshotUpdate::Wall {
            avatars_changed: true,
        };
    }
    if state.rows_revision == view.rows_revision {
        if state.revision == view.revision {
            if view.batch_timer == timer {
                return SnapshotUpdate::Unchanged;
            }
            view.batch_timer = timer;
            return SnapshotUpdate::Progress;
        }
        // 墙、缓存和勾选未替换，批次只发布轻量字段。保留完整版本供下一次手动任务校验。
        view.status.clone_from(&state.status);
        view.batch_timer = timer;
        view.stats.clone_from(&state.stats);
        view.running = state.running;
        view.paused = state.paused;
        view.account.clone_from(&state.account);
        view.last_message.clone_from(&state.last_message);
        view.auto_danmaku_enabled = state.auto_danmaku_enabled;
        view.auto_danmaku_offline_seconds = state.auto_danmaku_offline_seconds;
        view.cache_read_failed = state.cache_read_failed;
        view.revision = state.revision;
        return SnapshotUpdate::Progress;
    }
    // 同账号增量同步：原地替换真正变化的行，未变行保留原分配与对象地址；不再深复制整墙。
    // 重置、切换账号或恢复页面时仍走上面的完整重置路径，确保缓存与头像来源全部失效。
    let mut avatars_changed = state.medals.len() != view.medals.len();
    let mut fields_changed = avatars_changed;
    for (index, row) in state.medals.iter().enumerate() {
        if index >= view.medals.len() {
            view.medals.push(row.clone());
            continue;
        }
        if &view.medals[index] == row {
            continue;
        }
        {
            let old = &view.medals[index];
            avatars_changed |= row.anchor != old.anchor || row.avatar_url != old.avatar_url;
            if !fields_changed && !search.fields.is_empty() {
                fields_changed = row.anchor != old.anchor
                    || row.link_room() != old.link_room()
                    || row.name != old.name
                    || row.medal_name != old.medal_name;
            }
        }
        view.medals[index] = row.clone();
    }
    view.medals.truncate(state.medals.len());
    if fields_changed {
        *search = SearchCache::default();
    }
    view.uid = state.uid;
    view.account.clone_from(&state.account);
    if view.selected != state.selected {
        view.selected.clone_from(&state.selected);
    }
    view.saved_selection.clone_from(&state.saved_selection);
    view.last_message.clone_from(&state.last_message);
    view.auto_danmaku_enabled = state.auto_danmaku_enabled;
    view.auto_danmaku_offline_seconds = state.auto_danmaku_offline_seconds;
    view.refreshed_at = state.refreshed_at;
    view.cached_at = state.cached_at;
    view.sync_details = state.sync_details;
    view.auto_like = state.auto_like;
    view.cache_read_failed = state.cache_read_failed;
    view.wall_ready = state.wall_ready.clone();
    view.rows_revision = state.rows_revision;
    view.durable_revision = state.durable_revision;
    view.status.clone_from(&state.status);
    view.batch_timer = timer;
    view.running = state.running;
    view.paused = state.paused;
    view.stats.clone_from(&state.stats);
    view.revision = state.revision;
    drop(state);
    SnapshotUpdate::Wall { avatars_changed }
}

impl CacheChange {
    fn success(self) -> &'static str {
        match self {
            Self::Selection => "已保存该账号的主播选择",
            Self::Danmaku { .. } => "已保存本账号的任务弹幕和离线时长",
            Self::DisableDanmaku => "已关闭本账号的自动弹幕",
            Self::Options { .. } => "已保存当前账号的勋章墙设置，下次进入或刷新时生效",
            Self::ClearObservations => {
                "已清除本账号的本地观测。勾选主播后点「查询任务」可重新获取进度。"
            }
            Self::RoomLinks => "直播间房间号已保存",
            Self::StreamTimes => "最近开播与下播本机观测时间已保存（不含完整历史）",
        }
    }

    // 先改副本再写入数据库。只有写入成功才返回可发布的状态，失败时下次保存仍从原始观测和偏好开始。
    fn save(
        self,
        mut next: MedalState,
        write: impl FnOnce(&MedalState) -> Result<()>,
    ) -> Result<MedalState> {
        match self {
            Self::RoomLinks | Self::StreamTimes => {} // 实时查询已更新共享状态，直接持久化最新快照。
            Self::Selection => {
                // 保存空名单仍留下明确记录，并关闭依赖名单的自动任务。
                next.saved_selection = Some(Arc::new(next.selected.clone()));
                next.auto_like = next.auto_like_enabled();
                if next.selected.is_empty() {
                    next.auto_danmaku_enabled = false;
                }
            }
            Self::Options {
                auto_like,
                sync_details,
            } => {
                ensure!(
                    !auto_like
                        || next
                            .saved_selection
                            .as_ref()
                            .is_some_and(|ids| !ids.is_empty()),
                    "请先勾选主播并保存选择"
                );
                (next.auto_like, next.sync_details) = (auto_like, sync_details);
            }
            Self::Danmaku {
                enabled,
                offline_seconds,
            } => {
                ensure!(
                    !enabled
                        || next
                            .saved_selection
                            .as_ref()
                            .is_some_and(|ids| !ids.is_empty()),
                    "请先勾选主播并保存选择"
                );
                if enabled {
                    medal::validate_message(&next.last_message)?;
                }
                ensure!(offline_seconds >= 60, "离线时长至少为 1 分钟");
                next.auto_danmaku_enabled = enabled;
                next.auto_danmaku_offline_seconds = offline_seconds;
            }
            Self::DisableDanmaku => next.auto_danmaku_enabled = false,
            Self::ClearObservations => {
                // 使任务日期失效后，旧进度不再参与展示或跳过判断。墙上返回的今日获取量与勾选名单仍保留。
                next.clear_observations();
            }
        }
        write(&next)?;
        Ok(next)
    }
}

// 写盘已成功但内存基线过期，是需要刷新核对的独立结果；不能将其误报为数据库未写入。
#[derive(Debug)]
struct SavedNotApplied {
    reason: &'static str,
}
impl std::fmt::Display for SavedNotApplied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "已保存到本机，但{}，本次更改未套用到当前界面",
            self.reason
        )
    }
}
impl std::error::Error for SavedNotApplied {}

// 写盘成功后只把本操作的持久化字段合并到同账号、同一持久化基线的当前状态。
// merge_monitor 只合并实时状态、采样时间及必要的标题撤销，不推进 durable_revision。
// 发布时按动作合并字段，使这些新实时观测既不会让保存失效，也不会被旧快照覆盖。
fn publish_saved(
    state: &SharedMedals,
    change: CacheChange,
    result: Result<MedalState>,
) -> Result<&'static str> {
    let next = result?;
    let mut current = state.lock().unwrap();
    if current.uid != next.uid {
        return Err(SavedNotApplied {
            reason: "账号已切换",
        }
        .into());
    }
    if current.durable_revision != next.durable_revision {
        return Err(SavedNotApplied {
            reason: "勋章墙已重新加载或发生了其他持久化变更",
        }
        .into());
    }
    match change {
        CacheChange::Selection => {
            current.saved_selection = next.saved_selection;
            current.auto_like = next.auto_like;
            current.auto_danmaku_enabled = next.auto_danmaku_enabled;
        }
        CacheChange::Options { .. } => {
            current.auto_like = next.auto_like;
            current.sync_details = next.sync_details;
        }
        CacheChange::DisableDanmaku => current.auto_danmaku_enabled = false,
        CacheChange::Danmaku { .. } => {
            if next.auto_danmaku_enabled && !current.auto_danmaku_enabled {
                // 开关只保存偏好，不把本次点击当成启动或跨天事件。
                current.auto_danmaku_checked_day = medal::beijing_day(crate::model::now());
                current.auto_danmaku_next = None;
            } else if current.auto_danmaku_next.is_some()
                && current.auto_danmaku_offline_seconds != next.auto_danmaku_offline_seconds {
                current.auto_danmaku_checked_day = 0;
            }
            current.auto_danmaku_enabled = next.auto_danmaku_enabled;
            current.auto_danmaku_offline_seconds = next.auto_danmaku_offline_seconds;
            current.last_message = next.last_message;
        }
        CacheChange::ClearObservations => current.clear_observations(),
        CacheChange::RoomLinks | CacheChange::StreamTimes => return Ok(change.success()),
    }
    current.rows_changed();
    Ok(change.success())
}

const ROOM_HOVER_DELAY: Duration = Duration::from_millis(100);

fn stream_time_label(title: &str, time: Option<u64>) -> String {
    let formatted = crate::model::local_timestamp(time);
    format!(
        "{title}（最近一次本机观测，不含完整历史）：{}",
        if formatted.is_empty() {
            "尚未记录"
        } else {
            &formatted
        }
    )
}

fn monitored_title(view: &crate::model::View, room: u64, anchor: u64) -> Option<String> {
    if !view.running || room == 0 {
        return None;
    }
    // 同房号可能来自多个配置项；不能跳过冲突快照再拿另一条旧标题。
    if view.rooms.iter().any(|r| {
        r.id == room
            && ((r.anchor != 0 && r.anchor != anchor)
                || matches!(r.live, Some(status) if status != 1))
    }) {
        return None;
    }
    view.rooms
        .iter()
        .find(|r| r.id == room && r.live == Some(1) && !r.title.trim().is_empty())
        .map(|r| r.title.trim().chars().take(160).collect())
}

impl MedalPanel {
    /// 批量预览以锚点身份重新校验；只返回当前勾选的展示副本，不暴露可变共享状态。
    pub(crate) fn selected_medals(&self) -> Vec<Medal> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.uid == 0 || state.uid != self.view.uid {
            return Vec::new();
        }
        state
            .medals
            .iter()
            .filter(|medal| self.view.selected.contains(&medal.anchor))
            .cloned()
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn render_fixture(
        &mut self,
        mode: ViewMode,
        select: bool,
        cx: &mut Context<Self>,
    ) -> ListState {
        assert!(self.preview);
        if !select {
            let mut state = self.state.lock().unwrap();
            let sample = state.medals[0].clone();
            state.medals = (1..=500)
                .map(|anchor| Medal {
                    anchor,
                    ..sample.clone()
                })
                .collect();
            state.selected.clear();
            state.rows_changed();
            self.search_cache = Default::default();
            self.view = state.clone();
            self.view_mode = mode;
            self.scroll.top();
            cx.notify();
        } else {
            self.selection = medal_selection::WallSelection::new(&[Filter::Live, Filter::Selected]);
            self.set_selected(201, true, cx);
            assert!(self.view.selected.contains(&201));
        }
        self.scroll.state.clone()
    }

    #[cfg(test)]
    pub(crate) fn render_details_fixture(
        &mut self,
        mode: ViewMode,
        cx: &mut Context<Self>,
    ) -> ListState {
        let scroll = self.render_fixture(mode, false, cx);
        let mut state = self.state.lock().unwrap();
        for medal in &mut state.medals {
            medal.note = "任务提示样例".into();
            medal.stream_times.last_offline = (medal.anchor % 2 == 0).then_some(1_735_000_000);
            medal.stream_times.last_live = (medal.anchor % 2 == 0).then_some(1_734_999_000);
        }
        state.rows_changed();
        self.view = state.clone();
        scroll
    }

    pub fn new(
        logs: Shared,
        account: Rc<Account>,
        preview: bool,
        preferences: &ui_layout::Preferences,
        room_opener: &crate::room_open::RoomOpener,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 预览数据直接进入共享状态；view 首次显示时仍通过统一同步入口取得，确保头像与搜索索引一并建立。
        let view = if preview {
            medal::preview_state()
        } else {
            MedalState::default()
        };
        let filters = &preferences.medal_filters;
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索主播、勋章、房间号或 UID")
                .default_value(filters.search.clone())
        });
        let message =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入任务弹幕，最多20字"));
        let danmaku_offline = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("离线阈值（分钟）")
                .default_value("60")
        });
        let subscription =
            cx.subscribe_in(&search, window, |panel, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    panel.filter_changed(cx);
                }
            });
        Self {
            state: Arc::new(Mutex::new(view)),
            view: MedalState::default(),
            logs,
            account,
            runner: None,
            batch_log: None,
            saving: None,
            room_lookup: None,
            rooms_dirty: false,
            times_dirty: false,
            times_retry_at: 0,
            monitor_revision: 0,
            last_refresh_attempt: None,
            preview,
            room_opener: room_opener.clone(),
            closing: false,
            restore_busy: false,
            filter: filters.filter,
            monitor_filter: MonitorFilter::All,
            activity_filter: ActivityFilter::All,
            monitored: MonitoredRooms::default(),
            activity: Rc::new(crate::room_activity::ActivityIndex::default()),
            activity_revision: 0,
            task_scope: filters.task_scope,
            selection: medal_selection::WallSelection::new(&filters.highlights),
            view_mode: preferences.medals,
            show_task_details: filters.show_task_details,
            hide_completed_task_progress: filters.hide_completed_task_progress,
            feed_hovered: Cell::new(None),
            detail_focus: Default::default(),
            search,
            search_cache: Default::default(),
            message,
            danmaku_offline,
            scroll: Default::default(),
            avatars: None,
            wall_updates: None,
            avatar_sources: HashMap::new(),
            avatar_paths: HashMap::new(),
            preview_avatars: HashMap::new(),
            layout: None,
            image_cache: RetainAllImageCache::new(cx),
            suspended: true,
            snapshot_valid: false,
            message_uid: 0,
            message_pending: false,
            avatar_retry: false,
            avatar_start_failed: false,
            _subscriptions: vec![subscription],
        }
    }
    /// 导航进页时判断是否启动勋章批次。恢复窗口、搜索和重绘只更新展示，仍可能按需加载头像。
    pub fn on_enter(&mut self, cx: &mut Context<Self>) {
        if self.preview || self.operations_blocked() {
            return;
        }
        let now = crate::model::now();
        let due = auto_refresh_due(&self.state.lock().unwrap(), self.last_refresh_attempt, now);
        if due {
            self.start(Action::Enter, None, cx);
        }
    }
    /// 保存新的播放器偏好后立即生效，不重启勋章批次或清除缓存。
    pub fn set_room_opener(&mut self, opener: crate::room_open::RoomOpener) {
        self.room_opener = opener;
    }
    pub(crate) fn sync_monitored_rooms(
        &mut self,
        rooms: &[u64],
        shared: &crate::model::Shared,
        revision: &mut Option<u64>,
        cx: &mut Context<Self>,
    ) {
        // 锁内只比较和复制数字身份；不克隆标题、昵称和开播时间，也不在锁内遍历勋章墙。
        let state = shared.lock().unwrap_or_else(|e| e.into_inner());
        if *revision == Some(state.rooms_revision) {
            return;
        }
        *revision = Some(state.rooms_revision);
        if !self.monitored.sync_identities(rooms, &state.rooms) {
            return;
        }
        drop(state);
        self.monitored.rebuild(&self.view.medals);
        self.search_cache.get_mut().key = None;
        if self.monitor_filter != MonitorFilter::All {
            self.selection.cancel_drag();
            self.feed_hovered.set(None);
            self.scroll.top();
        }
        cx.notify();
    }

    pub(crate) fn scope_wall(&self) -> crate::medal::SharedMedals {
        self.state.clone()
    }

    pub(crate) fn set_activity(&mut self, index: Rc<crate::room_activity::ActivityIndex>, cx: &mut Context<Self>) {
        if !Rc::ptr_eq(&self.activity, &index) {
            self.activity = index;
            self.activity_revision = self.activity_revision.wrapping_add(1);
            if !matches!(self.activity_filter, ActivityFilter::All | ActivityFilter::Incomplete) {
                let old = self.search_cache.get_mut().visible.clone();
                if old != self.visible_indices(cx, medal::beijing_day(crate::model::now())) {
                    self.selection.cancel_drag();
                    self.feed_hovered.set(None);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn link_revision(&self) -> (u64, u64) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.uid, state.rows_revision)
    }

    pub(crate) fn linked_medal(&self, uid: u64, anchor: u64, room: u64) -> Option<Medal> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if uid == 0 || state.uid != uid {
            return None;
        }
        linked_row(&state.medals, anchor, room).cloned()
    }

    /// 详情只读当前账号勋章墙已加载的同一头像，不触发下载或重试。
    pub(crate) fn cached_host_image(&self, uid: u64, medal: &Medal) -> Option<ImageSource> {
        if uid == 0 || self.view.uid != uid || medal.anchor == 0 {
            return None;
        }
        let source = AvatarSource::new(medal.anchor, &medal.avatar_url);
        self.avatar_paths
            .get(&source)
            .cloned()
            .map(ImageSource::from)
    }

    pub(crate) fn locate_medal(
        &mut self,
        uid: u64,
        anchor: u64,
        room: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(medal) = self.linked_medal(uid, anchor, room) else {
            return false;
        };
        if self.closing || medal.anchor == 0 {
            return false;
        }
        self.filter = Filter::All;
        self.monitor_filter = MonitorFilter::All;
        self.activity_filter = ActivityFilter::All;
        self.search.update(cx, |input, cx| {
            input.set_value(format!("uid:{}", medal.anchor), window, cx)
        });
        self.filter_changed(cx);
        true
    }

    /// 消费详情事件时重新核对当前账号与主播，不复用可能过期的可见墙快照。
    pub(crate) fn room_detail_medal(&self, uid: u64, anchor: u64, room: u64) -> Option<Medal> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.uid != uid {
            return None;
        }
        state
            .medals
            .iter()
            .find(|medal| medal.anchor == anchor && (room == 0 || medal.link_room() == room))
            .cloned()
    }
    /// 用户详情查询只补跳转缓存，不把查询结果当作本轮任务或开关播观测。
    pub(crate) fn cache_detail_room(&mut self, uid: u64, anchor: u64, room: u64) -> Option<u64> {
        if self.restore_busy || self.closing || self.preview || room == 0 {
            return None;
        }
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.uid != uid {
            return None;
        }
        let medal = state
            .medals
            .iter_mut()
            .find(|medal| medal.anchor == anchor)?;
        // 在线墙若已确认新号码，优先使用它，避免迟到查询把新号码倒退。
        if medal.link_room() > 0 {
            return Some(medal.link_room());
        }
        medal.cached_room = Some(room);
        state.rows_changed();
        self.rooms_dirty = true;
        Some(room)
    }
    pub fn quick_like(&mut self, cx: &mut Context<Self>) {
        if self.preview || self.operations_blocked() {
            return;
        }
        self.start(Action::LikeSaved, None, cx);
    }
    /// 恢复等待的是旧批次和旧写入收尾，不能把恢复门闩本身算入 busy()。
    pub(crate) fn set_restore_busy(&mut self, busy: bool) {
        self.restore_busy = busy;
        if busy {
            self.room_lookup = None;
            self.selection.cancel_drag();
        }
    }
    fn operations_blocked(&self) -> bool {
        self.restore_busy || self.closing || self.busy()
    }
    /// 批次句柄和设置保存结果都回收后才允许下一次操作，避免旧快照与下一批同时写入同一账号的缓存。
    pub fn busy(&self) -> bool {
        self.runner.is_some() || self.saving.is_some()
    }
    /// 仅复制后台通知所需的轻量快照；不依赖可见页的 `view`，隐藏期间也保持最新。
    pub(crate) fn task_progress(&self) -> Option<crate::notification::TaskProgress> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .task_progress()
    }
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(runner) = &self.runner {
            let mut state = self.state.lock().unwrap();
            if !runner.can_control(&state) {
                return;
            }
            runner.stop();
            self.view.status = "正在停止勋章任务，等待已发送请求的响应…".into();
            self.view.paused = false;
            state.paused = false;
            state.status = self.view.status.clone();
            state.set_task_phase(crate::notification::TaskPhase::Stopped);
            state.revision += 1;
            cx.notify();
        }
    }
    pub fn shutdown(&mut self, cx: &mut Context<Self>) {
        self.wall_updates.take();
        if let Some(cache) = &mut self.avatars {
            cache.stop();
        }
        self.closing = true;
        self.stop(cx);
        if self.times_dirty && !self.restore_busy && !self.busy() {
            let snapshot = self.state.lock().unwrap().clone();
            if snapshot.refreshed_at > 0 {
                self.times_dirty = false;
                self.write_snapshot(CacheChange::StreamTimes, snapshot, cx);
            }
        }
        cx.notify();
    }
    /// 重置账号时还要清空共享状态和输入草稿。普通切页只挂起界面，保留这些内容。
    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        self.reset_account_state(window, cx)?;
        self.filter = Filter::All;
        self.selection = Default::default();
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.filter_changed(cx);
        Ok(())
    }
    /// 恢复时直接套用本次读到的偏好，不先发布旧面板的筛选或默认值。
    pub(crate) fn reset_with_preferences(
        &mut self,
        preferences: &ui_layout::Preferences,
        room_opener: crate::room_open::RoomOpener,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.reset_account_state(window, cx)?;
        let filters = &preferences.medal_filters;
        self.filter = filters.filter;
        self.selection = medal_selection::WallSelection::new(&filters.highlights);
        self.task_scope = filters.task_scope;
        self.show_task_details = filters.show_task_details;
        self.hide_completed_task_progress = filters.hide_completed_task_progress;
        self.view_mode = preferences.medals;
        self.room_opener = room_opener;
        self.search.update(cx, |input, cx| {
            input.set_value(filters.search.clone(), window, cx)
        });
        cx.notify();
        Ok(())
    }
    fn reset_account_state(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        ensure!(!self.busy(), "请先停止勋章任务并等待结束");
        self.suspend_ui(window, cx);
        self.rooms_dirty = false;
        self.times_dirty = false;
        self.times_retry_at = 0;
        self.monitor_revision = 0;
        self.last_refresh_attempt = None;
        self.batch_log = None;
        self.view = MedalState::default();
        self.message_uid = 0;
        self.message_pending = false;
        self.monitor_filter = MonitorFilter::All;
        self.activity_filter = ActivityFilter::All;
        self.activity = Rc::default();
        self.scroll = Default::default();
        *self.state.lock().unwrap() = self.view.clone();
        self.message
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.danmaku_offline
            .update(cx, |input, cx| input.set_value("60", window, cx));
        Ok(())
    }
    /// 隐藏时取消头像下载并清理图片资源，保留后台任务、勾选、搜索及弹幕输入草稿。
    pub fn suspend_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 框选和房间查询结果作废，手动任务范围作为界面偏好保留。
        if self.suspended {
            return;
        }
        self.suspended = true;
        self.feed_hovered.set(None);
        self.room_lookup = None;
        self.selection.cancel_drag();
        self.wall_updates.take();
        self.avatars.take(); // 析构会取消排队工作及在途 HTTP，磁盘头像缓存仍保留。
        self.avatar_sources = HashMap::new();
        self.avatar_paths = HashMap::new();
        self.image_cache
            .update(cx, |cache, cx| cache.clear(window, cx));
        for (_, image) in self.preview_avatars.drain() {
            ImageSource::from(image).remove_asset(cx);
        }
        self.preview_avatars = HashMap::new();
        self.view = MedalState::default();
        self.search_cache = Default::default();
        self.snapshot_valid = false;
        self.avatar_retry = false;
        self.avatar_start_failed = false;
        self.layout = None;
        self.scroll.suspend();
    }
    /// 隐藏时仍回收已完成的任务句柄；可见时才复制变化快照、启动头像及消费图片结果。
    pub fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>, visible: bool) {
        self.poll_save(cx);
        if self.runner.as_ref().is_some_and(MedalRunner::finished) {
            self.runner.take();
            if visible {
                cx.notify();
            }
        }
        // 父窗口定时器和墙/头像唤醒都走此处。仍回收旧任务，但不消费脏标志或启动新的读写。
        if self.restore_busy {
            self.suspend_ui(window, cx);
            return;
        }
        if visible && !self.closing && self.saving.is_none() {
            self.poll_room_lookup(cx);
        }
        // 查询可以与批次并行，写盘等到批次结束，避免旧快照覆盖新墙。
        if self.rooms_dirty && !self.busy() {
            self.rooms_dirty = false;
            let snapshot = self.state.lock().unwrap().clone();
            if snapshot.refreshed_at > 0 {
                self.write_snapshot(CacheChange::RoomLinks, snapshot, cx);
            }
        }
        // 隐藏页面也消费工作台已发布的状态，保存观测不依赖用户停留在墙上。
        if !self.preview && !self.closing {
            if let Some(api) = self.account.current() {
                let revision = api.room_revision();
                if revision != self.monitor_revision {
                    if self.state.lock().unwrap().merge_monitor(&api) {
                        self.times_dirty = true;
                        self.times_retry_at = 0;
                    }
                    self.monitor_revision = revision;
                }
            }
        }
        self.tick_automatic(cx);
        if self.times_dirty && crate::model::now() >= self.times_retry_at && !self.busy() {
            self.times_dirty = false;
            let snapshot = self.state.lock().unwrap().clone();
            if snapshot.refreshed_at > 0 {
                self.write_snapshot(CacheChange::StreamTimes, snapshot, cx);
            }
        }
        if !visible {
            self.suspend_ui(window, cx);
            return;
        }
        self.suspended = false;
        // 视口宽度和字号都影响列数与行高。即使没有业务数据变化，缩放或调整窗口后也需要重新布局。
        let layout = (
            self.scroll.state.viewport_bounds().size.width,
            window.rem_size(),
        );
        if self.layout != Some(layout) {
            self.layout = Some(layout);
            cx.notify();
        }
        let update = sync_snapshot(
            &self.state,
            &mut self.view,
            self.snapshot_valid,
            self.search_cache.get_mut(),
        );
        if matches!(update, SnapshotUpdate::Wall { .. }) {
            self.monitored.count_links(&self.view.medals);
        }
        if update != SnapshotUpdate::Unchanged {
            // 账号切换时重置输入。首次缓存读取失败后允许补载一次，保留等待期间的草稿。
            if self.view.uid != self.message_uid
                || (self.message_pending
                    && !self.view.cache_read_failed
                    && self.message.read(cx).value().is_empty())
            {
                self.message.update(cx, |input, cx| {
                    input.set_value(self.view.last_message.clone(), window, cx)
                });
                self.danmaku_offline.update(cx, |input, cx| {
                    input.set_value(
                        (self.view.auto_danmaku_offline_seconds / 60)
                            .max(1)
                            .to_string(),
                        window,
                        cx,
                    )
                });
                self.message_uid = self.view.uid;
            }
            self.message_pending = self.view.cache_read_failed;
            self.snapshot_valid = true;
            if matches!(
                update,
                SnapshotUpdate::Wall {
                    avatars_changed: true
                }
            ) {
                self.reconcile_avatars(window, cx);
            }
            cx.notify();
        }
        if !self.closing {
            if !self.preview && self.wall_updates.is_none() {
                let ready = self.state.lock().unwrap().wall_ready.clone();
                let executor = cx.background_executor().clone();
                self.wall_updates = Some(cx.spawn_in(window, async move |weak, cx| loop {
                    ready.notified().await;
                    // 墙和头像共用通知。短暂等待让连续到达的结果能在一次更新中取出，空闲时这个监听任务挂起。
                    executor.timer(std::time::Duration::from_millis(16)).await;
                    let _ = cx.update(|window, cx| {
                        weak.update(cx, |panel, cx| {
                            if !panel.suspended && !panel.closing && !panel.restore_busy {
                                panel.tick(window, cx, true);
                            }
                        })
                    });
                    if weak.upgrade().is_none() {
                        break;
                    }
                }));
            }
            if !self.preview
                && !self.avatar_sources.is_empty()
                && self.avatars.is_none()
                && !self.avatar_start_failed
            {
                match AvatarCache::start(self.view.wall_ready.clone()) {
                    Ok(cache) => {
                        self.avatars = Some(cache);
                        cx.notify();
                    }
                    Err(error) => {
                        self.avatar_start_failed = true;
                        self.logs
                            .lock()
                            .unwrap()
                            .log(format!("头像缓存暂不可用：{error:#}"));
                    }
                }
            }
            if let Some(cache) = &mut self.avatars {
                // 上次有图片未能入队时，重绘会按最新视口重新提交，避免追赶已经滚出屏幕的请求。
                if std::mem::take(&mut self.avatar_retry) {
                    cx.notify();
                }
                // 通道关闭后重绘无法让头像入队。收完已有结果，等下次启动刷新批次或重新显示页面时再创建加载器。
                let closed = cache.closed();
                let loaded = cache.drain();
                if closed {
                    self.avatars.take();
                    self.avatar_retry = false;
                    self.avatar_start_failed = true;
                }
                self.accept_avatars(loaded, cx);
            }
        }
    }
    /// 墙数据变化时按主播建立头像来源索引，绘制和提交下载请求共用规范化后的地址。失效图片只从界面缓存移除。
    fn reconcile_avatars(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.avatar_sources = self
            .view
            .medals
            .iter()
            .map(|medal| {
                (
                    medal.anchor,
                    AvatarSource::new(medal.anchor, &medal.avatar_url),
                )
            })
            .collect();
        if let Some(cache) = &mut self.avatars {
            cache.retain_sources(&self.avatar_sources);
        }
        let mut removed = Vec::new();
        self.avatar_paths.retain(|source, path| {
            let keep = source.is_current(&self.avatar_sources);
            if !keep {
                removed.push(path.clone());
            }
            keep
        });
        if !removed.is_empty() {
            self.image_cache.update(cx, |cache, cx| {
                for path in removed {
                    cache.remove(&Resource::from(path), window, cx);
                }
            });
        }
    }
    fn accept_avatars(&mut self, loaded: Vec<medal_avatar::LoadedAvatar>, cx: &mut Context<Self>) {
        let mut changed = false;
        for loaded in loaded {
            // 刷新可能已移除该主播或换了头像。加载器初始化错误没有对应主播，仍需保留这类错误供日志记录。
            if !loaded.source.is_empty() && !loaded.source.is_current(&self.avatar_sources) {
                continue;
            }
            match loaded.result {
                Ok(Some(path)) => {
                    self.avatar_paths.insert(loaded.source, path);
                    changed = true;
                }
                Ok(None) => {} // 接口未给出有效地址且本地也没有头像，使用文字头像。
                Err(error) => self
                    .logs
                    .lock()
                    .unwrap()
                    .log(format!("勋章头像加载失败，将使用文字头像：{error}")),
            }
        }
        if changed {
            cx.notify();
        }
    }
    fn feedback(&mut self, result: Result<()>, success: &str, cx: &mut Context<Self>) {
        let status = match result {
            Ok(()) => success.to_string(),
            Err(error) => {
                let message = format!("操作失败：{error:#}");
                self.logs.lock().unwrap().log(format!("勋章墙 · {message}"));
                message
            }
        };
        let mut state = self.state.lock().unwrap();
        state.status = status.clone();
        if !state.running {
            state.batch_timer = Default::default();
        }
        state.revision += 1;
        self.view.status = status;
        self.view.batch_timer = state.batch_timer;
        cx.notify();
    }
    fn tick_automatic(&mut self, cx: &mut Context<Self>) {
        if self.preview || self.operations_blocked() {
            return;
        }
        let now = crate::model::now();
        let day = medal::beijing_day(now);
        let Some(api) = self.account.current() else {
            if !self
                .last_refresh_attempt
                .is_some_and(|last| now.checked_sub(last).is_some_and(|age| age < 30))
            {
                self.last_refresh_attempt = Some(now);
                match self.account.saved_api() {
                    Ok(Some(api)) if !api.expired() => {
                        self.start(Action::Refresh, None, cx);
                    }
                    Err(error) => {
                        self.logs
                            .lock()
                            .unwrap()
                            .log(format!("勋章墙 · 无法加载自动任务账号：{error:#}"));
                    }
                    _ => {}
                }
            }
            return;
        };
        if api.expired() || api.cooldown_seconds() > 0 {
            return;
        }
        let mut state = self.state.lock().unwrap();
        let same_account =
            state.uid != 0 && api.local_medal_uid().is_none_or(|uid| uid == state.uid);
        let todays_wall = state.refreshed_at != 0 && medal::beijing_day(state.refreshed_at) == day;
        let danmaku_due = state.danmaku_due(day, now);
        if !same_account
            || state.refreshed_at == 0
            || state.cache_read_failed
            || (danmaku_due && !todays_wall)
        {
            drop(state);
            if !self
                .last_refresh_attempt
                .is_some_and(|last| now.checked_sub(last).is_some_and(|age| age < 30))
            {
                self.start(Action::Refresh, None, cx);
            }
            return;
        }
        if danmaku_due {
            if let Some((message, anchors)) = state.auto_danmaku_plan(day, now) {
                let targets = TaskTargets::new(&state, day, anchors);
                drop(state);
                if !self.start(Action::AutoDanmaku(message), Some(targets), cx) {
                    self.state.lock().unwrap().auto_danmaku_next = Some(now.saturating_add(30));
                }
                return;
            }
        }
        let anchors = state.take_auto_likes(day);
        if !anchors.is_empty() {
            let targets = TaskTargets::new(&state, day, anchors.clone());
            drop(state);
            if !self.start(Action::AutoLike, Some(targets), cx) {
                self.state.lock().unwrap().auto_like_pending.extend(anchors);
            }
        }
    }

    fn start(
        &mut self,
        action: Action,
        targets: Option<TaskTargets>,
        cx: &mut Context<Self>,
    ) -> bool {
        // 包括旧保存成功但未套用时的自动刷新，以及过期控件的迟到点击。
        if self.restore_busy || self.busy() {
            return false;
        }
        let result = (|| -> Result<()> {
            ensure!(!self.closing, "程序正在退出，不能启动新的勋章任务");
            ensure!(
                !self.preview && (targets.is_none() || !self.suspended || action.is_automatic()),
                "当前页面不能执行勋章任务"
            );
            let refresh = action.is_refresh();
            if refresh || matches!(action, Action::LikeSaved | Action::Like) {
                self.last_refresh_attempt = Some(crate::model::now());
            }
            let api = self.account.api()?;
            let runner = MedalRunner::start(
                api,
                self.state.clone(),
                self.logs.clone(),
                action,
                targets,
            )?;
            self.batch_log = Some(runner.batch_log.clone());
            self.runner = Some(runner);
            if refresh {
                // 进页或手动刷新成功启动后，允许失败头像再次入队。先收下已到达的结果，避免把成功的图片重新下载。
                self.avatar_start_failed = false;
                if let Some(cache) = &mut self.avatars {
                    let loaded = cache.retry_failed();
                    self.accept_avatars(loaded, cx);
                }
            }
            // 即时显示进度，整面墙只由 tick 按版本同步，避免连续复制两次。
            {
                let state = self.state.lock().unwrap();
                self.view.status.clone_from(&state.status);
                self.view.batch_timer = state.batch_timer;
                self.view.running = state.running;
                self.view.paused = state.paused;
            }
            Ok(())
        })();
        let started = result.is_ok();
        match result {
            Err(error) => self.feedback(Err(error), "", cx),
            Ok(()) => cx.notify(),
        }
        started
    }
    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if self.closing || self.restore_busy {
            return;
        }
        if let Some(runner) = &self.runner {
            let mut state = self.state.lock().unwrap();
            if !runner.can_control(&state) {
                return;
            }
            let paused = !state.paused;
            runner.pause(paused);
            // 只同步暂停标记。后台若还有其他变更，保留版本差异交给 tick 一次性接收。
            let in_sync = self.view.revision == state.revision && self.view.uid == state.uid;
            state.paused = paused;
            state.set_task_phase(if paused {
                crate::notification::TaskPhase::Paused
            } else {
                crate::notification::TaskPhase::Running
            });
            state.revision += 1;
            self.view.paused = paused;
            if in_sync {
                self.view.revision = state.revision;
            }
            cx.notify();
        }
    }
    fn set_selected(&mut self, anchor: u64, selected: bool, cx: &mut Context<Self>) {
        // 单个勾选仅修改当前草稿，不提交 saved_selection；完整版本检查拦截点击时已经过期的界面行。
        if self.operations_blocked() || self.view.refreshed_at == 0 {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.uid != self.view.uid || state.revision != self.view.revision {
            return;
        }
        if selected {
            state.selected.insert(anchor);
        } else {
            state.selected.remove(&anchor);
        }
        state.revision += 1;
        self.view.selected.clone_from(&state.selected);
        self.view.revision = state.revision;
        cx.notify();
    }
    // 返回整面墙中符合条件的下标，顺序与墙一致。列表只绘制其中一部分，批量勾选和跨屏框选则需要完整结果。
    fn visible_indices(&self, cx: &App, day: u64) -> Rc<Vec<usize>> {
        self.search_cache.borrow_mut().filtered_activity(
            &self.view,
            self.filter,
            day,
            &self.search.read(cx).value(),
            self.monitor_filter,
            &self.monitored,
            self.activity_filter,
            self.activity_revision,
            &self.activity,
        )
    }
    /// “全选当前/取消当前”覆盖全部筛选和搜索结果，包括尚未滚动到的行。先固定结果，避免“已选择”边取消边缩短。
    fn select_visible(&mut self, selected: bool, cx: &mut Context<Self>) {
        if self.operations_blocked() || self.view.refreshed_at == 0 {
            return;
        }
        let rows = self.visible_indices(cx, medal::beijing_day(crate::model::now()));
        let mut state = self.state.lock().unwrap();
        if state.uid != self.view.uid || state.revision != self.view.revision {
            return;
        }
        for &index in rows.iter() {
            let row = &self.view.medals[index];
            if selected {
                state.selected.insert(row.anchor);
            } else {
                state.selected.remove(&row.anchor);
            }
        }
        state.revision += 1;
        self.view.selected.clone_from(&state.selected);
        self.view.revision = state.revision;
        cx.notify();
    }
    fn save_selection(&mut self, cx: &mut Context<Self>) {
        self.save_change(CacheChange::Selection, cx);
    }
    fn set_options(&mut self, auto_like: bool, sync_details: bool, cx: &mut Context<Self>) {
        if !self.preview {
            self.save_change(
                CacheChange::Options {
                    auto_like,
                    sync_details,
                },
                cx,
            );
        }
    }
    fn save_danmaku_options(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.preview {
            return;
        }
        let Some(offline_seconds) = self
            .danmaku_offline
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&minutes| minutes > 0)
            .and_then(|minutes| minutes.checked_mul(60))
        else {
            return self.feedback(Err(anyhow::anyhow!("离线阈值必须是正整数分钟")), "", cx);
        };
        self.save_change(
            CacheChange::Danmaku {
                enabled,
                offline_seconds,
            },
            cx,
        );
    }
    /// 清除本地储存值、获得记录和备注，使任务进度待查。此操作不会向服务端提交变更。
    fn clear_observations(&mut self, cx: &mut Context<Self>) {
        self.save_change(CacheChange::ClearObservations, cx);
    }
    fn save_change(&mut self, change: CacheChange, cx: &mut Context<Self>) {
        if self.operations_blocked() {
            return;
        }
        // 只提交用户当前看见的在线快照。后台刚更新而界面还没同步时，提示稍后再试。
        let snapshot = {
            let state = self.state.lock().unwrap();
            (state.refreshed_at > 0
                && state.uid == self.view.uid
                && state.revision == self.view.revision)
                .then(|| state.clone())
        };
        let Some(mut snapshot) = snapshot else {
            self.feedback(Err(anyhow::anyhow!("请等待勋章墙更新完成后重试")), "", cx);
            return;
        };
        if matches!(change, CacheChange::Danmaku { .. }) {
            snapshot.last_message = self.message.read(cx).value().trim().to_owned();
        }
        self.selection.cancel_drag();
        if self.preview {
            let result =
                publish_saved(&self.state, change, change.save(snapshot, |_| Ok(()))).map(|_| ());
            self.feedback(result, change.success(), cx);
            self.view = self.state.lock().unwrap().clone();
            return;
        }
        self.write_snapshot(change, snapshot, cx);
    }
    // 后台执行序列化和数据库写入，界面在 tick 中非阻塞地接收结果，写盘期间不持有共享状态锁。
    fn write_snapshot(
        &mut self,
        change: CacheChange,
        snapshot: MedalState,
        cx: &mut Context<Self>,
    ) {
        if self.restore_busy {
            return;
        }
        let (tx, reply) = std::sync::mpsc::channel();
        self.saving = Some(CacheSave { change, reply });
        cx.background_executor()
            .spawn(async move {
                let _ = tx.send(change.save(snapshot, medal::save_cache));
            })
            .detach();
        cx.notify();
    }
    // 即使窗口隐藏也要收取结果，账号切换、任务启动和退出都等到提交结束。
    fn poll_save(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = &self.saving else {
            return;
        };
        let result = match pending.reply.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(anyhow::anyhow!("勋章保存任务意外结束，请刷新核对")),
        };
        let change = pending.change;
        self.saving = None;
        if matches!(change, CacheChange::RoomLinks | CacheChange::StreamTimes) {
            match result {
                Ok(_) => cx.notify(), // 不用跳转缓存的保存结果覆盖任务状态。
                Err(error) => {
                    if matches!(change, CacheChange::StreamTimes) {
                        self.times_dirty = true;
                        self.times_retry_at = crate::model::now().saturating_add(30);
                    }
                    self.feedback(Err(error), "", cx);
                }
            }
            return;
        }
        match publish_saved(&self.state, change, result) {
            Ok(success) => self.feedback(Ok(()), success, cx),
            Err(error) if error.is::<SavedNotApplied>() => {
                let message = error.to_string();
                let started =
                    !self.preview && !self.closing && self.start(Action::Refresh, None, cx);
                let notice = if started {
                    format!("{message}；已开始刷新勋章墙，请稍候核对")
                } else {
                    format!("{message}；自动刷新未能启动，请手动刷新核对")
                };
                self.logs.lock().unwrap().log(format!("勋章墙 · {notice}"));
                // 磁盘已提交，不显示为“操作失败”；保留明确提示，直到刷新任务发布新的进度。
                self.feedback(Ok(()), &notice, cx);
            }
            Err(error) => self.feedback(Err(error), "", cx),
        }
    }

    /// 个人空间与直播间共用「直播间打开方式」；账号切换后忽略旧墙遗留的点击。
    fn open_medal_space(&mut self, anchor: u64, cx: &mut Context<Self>) {
        if self.preview || self.closing || anchor == 0 {
            return;
        }
        if self.state.lock().unwrap().uid != self.view.uid {
            return;
        }
        match self.room_opener.open_space(anchor) {
            Ok(outcome) => self.feedback(Ok(()), &outcome.message(), cx),
            Err(error) => self.feedback(Err(error), "", cx),
        }
    }

    /// 卡片和列表行共用详情入口。交互层只传递当前快照中的身份，避免点击旧行时
    /// 复用已经切换账号或更新过的房间号；勾选框和框选本身仍由各自的事件处理器负责。
    fn emit_medal_detail(&mut self, uid: u64, anchor: u64, room: u64, cx: &mut Context<Self>) {
        if self.preview || self.closing || self.restore_busy || uid == 0 || anchor == 0 {
            return;
        }
        if self.state.lock().unwrap().uid != uid {
            return;
        }
        #[cfg(test)]
        DETAIL_TEST_EVENTS.with_borrow_mut(|events| events.push((uid, anchor, room)));
        cx.emit(OpenRoomDetail { uid, anchor, room });
    }

    fn open_medal_room(&mut self, uid: u64, anchor: u64, cx: &mut Context<Self>) {
        if self.preview
            || self.closing
            || self.restore_busy
            || self.suspended
            || uid == 0
            || anchor == 0
        {
            return;
        }
        let room = {
            let state = self.state.lock().unwrap();
            if state.uid != uid {
                return;
            }
            let Some(row) = state.medals.iter().find(|row| row.anchor == anchor) else {
                return;
            };
            row.link_room()
        };
        if room > 0 {
            self.room_lookup = None;
            match self.room_opener.open(room) {
                Ok(outcome) => self.feedback(Ok(()), &outcome.message(), cx),
                Err(error) => self.feedback(Err(error), "", cx),
            }
            return;
        }
        if self
            .room_lookup
            .as_ref()
            .is_some_and(|lookup| lookup.anchor == anchor)
        {
            return;
        }
        let api = match self.account.api() {
            Ok(api) => api,
            Err(error) => return self.feedback(Err(error), "", cx),
        };
        let (tx, reply) = std::sync::mpsc::channel();
        self.room_lookup = Some(RoomLookup { uid, anchor, reply });
        cx.background_executor()
            .spawn(async move {
                let result = (|| -> Result<u64> {
                    let api = api.for_medals(Default::default())?;
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    let result = runtime.block_on(medal::lookup_link_room(&api, anchor));
                    runtime.shutdown_timeout(Duration::from_secs(1));
                    result
                })();
                let _ = tx.send(result);
            })
            .detach();
        cx.notify();
    }

    fn poll_room_lookup(&mut self, cx: &mut Context<Self>) {
        // 回来时先按账号和主播重新定位；若在线墙已给出更新号码，则优先使用新号码而非迟到的查询结果。
        let Some(lookup) = &self.room_lookup else {
            return;
        };
        let result = match lookup.reply.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(anyhow::anyhow!("直播间查询中断，请重试")),
        };
        let (uid, anchor) = (lookup.uid, lookup.anchor);
        self.room_lookup = None;
        cx.notify();
        let mut state = self.state.lock().unwrap();
        if state.uid != uid {
            return;
        }
        let Some(row) = state.medals.iter_mut().find(|row| row.anchor == anchor) else {
            return;
        };
        let room = if row.link_room() > 0 {
            row.link_room()
        } else {
            let room = match result {
                Ok(room) => room,
                Err(error) => {
                    drop(state);
                    return self.feedback(Err(error), "", cx);
                }
            };
            row.cached_room = Some(room);
            state.rows_changed();
            self.rooms_dirty = true;
            room
        };
        drop(state);
        match self.room_opener.open(room) {
            Ok(outcome) => self.feedback(Ok(()), &outcome.message(), cx),
            Err(error) => self.feedback(Err(error), "", cx),
        }
    }
}

/// 墙过期，或自动点赞已开启且保存名单还有待查项时，才需要进页请求。同一天最近 30 秒内尝试过刷新或点赞就暂缓。
/// 跨日或时钟回拨后不沿用该间隔。手动按钮直接启动，跳过这里的进页判断。
fn auto_refresh_due(state: &MedalState, attempted: Option<u64>, now: u64) -> bool {
    let day = medal::beijing_day(now);
    (state.needs_refresh(now) || state.auto_like_due(day))
        && !attempted.is_some_and(|last| {
            medal::beijing_day(last) == day && now.checked_sub(last).is_some_and(|age| age < 30)
        })
}

// 仅查询和点赞服从手动任务范围；弹幕预览始终基于全部已勾选主播。
fn task_buttons_disabled(
    scope: TaskScope,
    blocked: bool,
    selected: usize,
    visible_selected: usize,
) -> (bool, bool) {
    let danmaku_disabled = blocked || selected == 0;
    let scoped_disabled =
        danmaku_disabled || (scope == TaskScope::Filtered && visible_selected == 0);
    (scoped_disabled, danmaku_disabled)
}

fn empty_message(view: &MedalState) -> &'static str {
    if !view.medals.is_empty() {
        "没有符合筛选条件的主播"
    } else if view.running {
        if view.paused {
            "勋章墙加载已暂停"
        } else {
            "正在获取勋章墙…"
        }
    } else if view.refreshed_at > 0 {
        "当前账号暂无勋章"
    } else if view.cached_at.is_some() {
        "本地暂无勋章，点击“刷新勋章墙”重新获取"
    } else {
        "尚未获取勋章，请确认账号和网络后重试"
    }
}

fn cache_label(timestamp: u64, now: u64) -> String {
    if timestamp == 0 || timestamp > now {
        return "本地缓存".into();
    }
    let age = now - timestamp;
    match age {
        0..60 => "本地缓存（刚刚）".into(),
        60..3600 => format!("本地缓存（{} 分钟前）", age / 60),
        3600..86400 => format!("本地缓存（{} 小时前）", age / 3600),
        _ => format!("本地缓存（{} 天前）", age / 86400),
    }
}

fn row() -> Div {
    div().flex().items_center().gap_3()
}
fn col() -> Div {
    div().flex().flex_col().gap_3()
}
#[track_caller]
fn label(value: impl Into<SharedString>) -> Stateful<Div> {
    // 元素身份由调用文件、行号和文本共同构成；移动调用点或插入注释会改变行号，需保留这一既定身份规则。
    let value = value.into();
    let caller = std::panic::Location::caller();
    label_with_id(
        format!("medal-label:{}:{}:{}", caller.file(), caller.line(), value),
        value,
    )
}
fn label_with_id(id: impl Into<ElementId>, value: impl Into<SharedString>) -> Stateful<Div> {
    let value = value.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(value.clone())
        .cursor_text()
        .child(gpui_kit::base::SelectableText::new("content", value))
}
fn chip(value: impl Into<SharedString>, color: Hsla, c: Colors) -> Div {
    div()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .bg(c.wash(color))
        .text_xs()
        .whitespace_nowrap()
        .text_color(color)
        .child(label(value))
}
// 测试只记录各组直接子项的实绘边界；非测试构建原样返回，不添加元素或改变身份。
fn measured_group(_key: &'static str, group: Div) -> Div {
    #[cfg(test)]
    let group = group.on_children_prepainted(move |items, _, _| {
        DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
            bounds.insert(_key, items);
        });
    });
    group
}
/// 储存亲密度使用固定的 100 刻度。超过刻度只限制进度条宽度，文字保留实际数值。
const STORED_SCALE: u64 = 100;
const FEED_DEFAULT_LIMIT: u64 = 100;

fn stored_progress(amount: Option<u64>) -> Option<(String, f32)> {
    let amount = amount.filter(|&n| n > 0)?;
    Some((
        format!("{amount}/{STORED_SCALE}"),
        progress_ratio(amount, STORED_SCALE),
    ))
}

fn progress_ratio(current: u64, target: u64) -> f32 {
    if target == 0 {
        0.
    } else {
        (current as f64 / target as f64).min(1.) as f32
    }
}

/// 低于等于100时默认用便于理解的100刻度；超过100或指针悬停时才显示接口上限。
/// 接口上限为0表示未知，文本忠实显示0且进度比例保持有限值。
fn feed_display(
    feed: u64,
    api_limit: u64,
    current_day: bool,
    show_api_limit: bool,
) -> (String, f32) {
    let limit = if show_api_limit || feed > FEED_DEFAULT_LIMIT {
        api_limit
    } else {
        FEED_DEFAULT_LIMIT
    };
    let unknown = if limit == 0 { " · 上限未知" } else { "" };
    let stale = if current_day { "" } else { " · 待刷新" };
    (
        format!("{feed}/{limit}{unknown}{stale}"),
        progress_ratio(feed, limit),
    )
}

// 接口可能先标记完成、稍后才更新计数。完成时画满进度条，保留原始分子和分母供用户核对。
fn task_display(progress: &medal::Progress) -> (String, f32) {
    let counts = format!("{}/{}", progress.current, progress.target);
    if progress.done {
        (format!("{counts} · 已完成"), 1.)
    } else {
        (counts, progress_ratio(progress.current, progress.target))
    }
}

fn meter(name: &'static str, value: String, ratio: f32, color: Hsla, c: Colors) -> Div {
    col()
        .min_w_0()
        .gap_1()
        .child(
            row()
                .gap_2()
                .justify_between()
                .text_xs()
                // 同一卡片可能同时显示多条数值和名称都相近的任务进度；标签身份必须包含指标名。
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(c.muted)
                        .child(label_with_id(format!("medal-meter-name:{name}"), name)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color)
                        .child(label_with_id(format!("medal-meter-value:{name}"), value)),
                ),
        )
        .child(
            div()
                .w_full()
                .h(rems(0.25))
                .rounded_full()
                .bg(c.line)
                .overflow_hidden()
                .child(div().h_full().w(relative(ratio)).rounded_full().bg(color)),
        )
}
fn avatar_placeholder(initial: String, c: Colors) -> Div {
    div()
        .size_10()
        .flex_shrink_0()
        .rounded_full()
        .bg(c.soft)
        .text_color(c.accent)
        .flex()
        .items_center()
        .justify_center()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .child(initial)
}
impl MedalPanel {
    /// 优先用离线预览图或本地头像。即使墙没有有效图片地址也可能命中磁盘缓存，缺图或渲染失败时显示主播首字。
    fn medal_identity(&self, medal: &Medal, c: Colors, cx: &mut Context<Self>) -> Div {
        let selected = self.view.selected.contains(&medal.anchor);
        let locked = self.operations_blocked() || self.view.refreshed_at == 0;
        let anchor = medal.anchor;
        let initial = medal.name.chars().next().unwrap_or('播').to_string();
        let source = self
            .preview_avatars
            .get(&anchor)
            .cloned()
            .map(ImageSource::from)
            .or_else(|| {
                self.avatar_sources
                    .get(&anchor)
                    .and_then(|key| self.avatar_paths.get(key))
                    .cloned()
                    .map(ImageSource::from)
            });
        let avatar = if let Some(source) = source {
            let fallback = initial.clone();
            img(source)
                .image_cache(&self.image_cache)
                .size_10()
                .flex_shrink_0()
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .with_fallback(move || avatar_placeholder(fallback.clone(), c).into_any_element())
                .into_any_element()
        } else {
            avatar_placeholder(initial, c).into_any_element()
        };
        let name = crate::model::host_name(&medal.name).to_owned();
        let uid = self.view.uid;
        let room = medal.link_room();
        let detail_label = if room == 0 {
            format!("查看 {name} 的主播详情（UID {anchor}，房间号待查询）")
        } else {
            format!("查看 {name} 的主播详情（UID {anchor}，房间号 {room}）")
        };
        let space_owner = cx.weak_entity();
        let anchor_name = div()
            .id(("medal-space", anchor))
            .min_w_0()
            .truncate()
            .font_weight(FontWeight::SEMIBOLD)
            .child(label(name.clone()))
            .when(anchor > 0 && !self.preview && !self.closing, |target| {
                let owner = space_owner.clone();
                Self::medal_link(
                    target,
                    // 个人空间与直播间共用同一打开方式和失败回退，不在链接处硬编码浏览器。
                    move |cx| {
                        let _ = owner.update(cx, |panel, cx| panel.open_medal_space(anchor, cx));
                    },
                    format!("打开 {name} 的个人空间"),
                    c,
                )
                .tooltip({
                    let tooltip_name = name.clone();
                    move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(format!(
                            "打开个人空间 · {tooltip_name}（UID {anchor}）"
                        ))
                        .build(window, cx)
                    }
                })
            });
        row()
            .gap_2()
            .min_w_0()
            .child(avatar)
            .child(
                col()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(
                        row()
                            .gap_1()
                            .min_w_0()
                            .child(anchor_name)
                            .when(medal.wearing, |line| {
                                line.child(chip("佩戴中", c.blue, c).flex_shrink_0())
                            }),
                    )
                    .child(
                        row()
                            .gap_1()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .px_1p5()
                                    .rounded_md()
                                    .bg(c.tint)
                                    .text_xs()
                                    .text_color(c.accent)
                                    .child(label(medal.medal_name.clone())),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(c.muted)
                                    .child(label(format!("Lv.{}", medal.level))),
                            ),
                    ),
            )
            .child(
                div()
                    .on_children_prepainted({
                        #[cfg(test)]
                        let test_anchor = anchor;
                        move |items, _, _| {
                            #[cfg(test)]
                            if let Some(bounds) = items.first() {
                                CHECKBOX_TEST_BOUNDS.with_borrow_mut(|all| {
                                    all.insert(test_anchor, *bounds);
                                });
                            }
                        }
                    })
                    .id(("medal-select-wrapper", anchor))
                    // 复选框点击只更改勾选状态，不能冒泡成整张卡片的详情点击。
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Checkbox::new(("medal-select", anchor))
                            .large()
                            .checked(selected)
                            .flex_shrink_0()
                            .p_1p5()
                            .rounded_md()
                            .accessibility_label(format!(
                                "选择主播 · {}",
                                crate::model::host_name(&medal.name)
                            ))
                            .tooltip(if selected {
                                "取消选择，后续批量任务将跳过这位主播。"
                            } else {
                                "将这位主播加入任务范围。勾选后不会立即执行任务。"
                            })
                            .disabled(locked)
                            .when(!locked, |item| {
                                item.cursor_pointer().hover(|style| style.bg(c.tint))
                            })
                            .on_change(cx.listener(move |panel, checked: &bool, _, cx| {
                                panel.set_selected(anchor, *checked, cx)
                            })),
                    ),
            )
            .when(
                !self.preview && !self.closing && uid > 0 && anchor > 0,
                |identity| {
                    identity.child(
                        div()
                            .flex_shrink_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                Button::new(("medal-detail", anchor))
                                    .small()
                                    .ghost()
                                    .label("详情")
                                    .accessibility_label(detail_label)
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        cx.stop_propagation();
                                        panel.emit_medal_detail(uid, anchor, room, cx);
                                    })),
                            ),
                    )
                },
            )
    }

    fn medal_progress(&self, medal: &Medal, day: u64, c: Colors, cx: &mut Context<Self>) -> Div {
        let intimacy = progress_ratio(medal.intimacy, medal.next_intimacy);
        // 当日总量取当天勋章墙或任务详情的读数，不能通过储存值增长推算。
        let feed = if medal.wall_day == day {
            medal.today_feed
        } else {
            0
        };
        let anchor = medal.anchor;
        let show_api_limit = self.feed_hovered.get() == Some(anchor);
        let (feed_value, feed_ratio) =
            feed_display(feed, medal.day_limit, medal.wall_day == day, show_api_limit);
        #[cfg(test)]
        FEED_TEST_VALUES.with_borrow_mut(|values| {
            values.insert(anchor, (feed_value.clone(), feed_ratio));
        });
        let feed_meter = meter(
            if medal.got_feed_today(day) {
                "今日已获取"
            } else {
                "今日获取"
            },
            feed_value,
            feed_ratio,
            c.green,
            c,
        );
        #[cfg(test)]
        let feed_meter = feed_meter.on_children_prepainted(move |items, _, _| {
            if let Some(bounds) = items.first() {
                FEED_TEST_BOUNDS.with_borrow_mut(|bounds_by_anchor| {
                    bounds_by_anchor.insert(anchor, *bounds);
                });
            }
        });
        let feed_meter = feed_meter
            .id(("medal-feed-meter", anchor))
            .on_hover(cx.listener(move |panel, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some(anchor)
                } else if panel.feed_hovered.get() == Some(anchor) {
                    None
                } else {
                    panel.feed_hovered.get()
                };
                if next != panel.feed_hovered.get() {
                    panel.feed_hovered.set(next);
                    cx.notify();
                }
            }));
        col()
            .gap_1()
            .min_w_0()
            .child(meter(
                "亲密度",
                format!(
                    "{}/{}  ({:.1}%)",
                    medal.intimacy,
                    medal.next_intimacy,
                    intimacy * 100.
                ),
                intimacy,
                c.accent,
                c,
            ))
            .child(feed_meter)
            .when_some(stored_progress(medal.free), |column, (value, ratio)| {
                column.child(meter("储存亲密度", value, ratio, c.purple, c))
            })
    }

    fn medal_link(
        target: Stateful<Div>,
        open: impl Fn(&mut App) + Clone + 'static,
        action: String,
        c: Colors,
    ) -> Stateful<Div> {
        let keyboard_open = open.clone();
        target
            .role(Role::Link)
            .aria_label(action)
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .hover(|style| style.text_color(c.accent).underline())
            .focus_visible(|style| style.text_color(c.accent).underline())
            .on_mouse_down(MouseButton::Left, |event, window, cx| {
                if !gpui_kit::base::TextSelection::is_selectable_at(event.position, window, cx) {
                    cx.stop_propagation();
                }
            })
            .on_key_down(move |event, window, cx| {
                if crate::ui::detail_key(event, window, cx) {
                    keyboard_open(cx);
                }
            })
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                if crate::ui::detail_click(event, window, cx) {
                    open(cx);
                }
            })
    }

    // 先用本次墙或房间查询得到的标题。缺失时尝试读取同房间的直播监控快照，锁正忙就直接显示占位提示。
    fn medal_room_hint(medal: &Medal, preview: bool, logs: &Shared) -> String {
        let room = medal.link_room();
        let action = if preview {
            "示例预览不打开外部直播间".into()
        } else if room == 0 && medal.anchor == 0 {
            "缺少房间号，无法打开直播间".into()
        } else if room == 0 {
            "点击查询房间号并打开直播间".into()
        } else {
            format!("打开 {} 的直播间", crate::model::host_name(&medal.name))
        };
        let title = medal.room_title.trim();
        if !title.is_empty() {
            format!("{title}\n{action}")
        } else if medal.live == Some(1) && room > 0 && !preview {
            let title = logs
                .try_lock()
                .ok()
                .and_then(|view| monitored_title(&view, room, medal.anchor));
            format!("{}\n{action}", title.as_deref().unwrap_or("暂无标题"))
        } else {
            action
        }
    }

    fn medal_status(&self, medal: &Medal, c: Colors, cx: &mut Context<Self>) -> Div {
        let anchor = medal.anchor;
        let uid = self.view.uid;
        let room = medal.link_room();
        let panel = cx.weak_entity();
        let live = match medal.live {
            Some(1) => "直播中",
            Some(2) => "轮播",
            Some(0) => "未开播",
            _ => "状态待确认",
        };
        let live_color = if medal.live == Some(1) {
            c.green
        } else {
            c.muted
        };
        let activity = self.monitored.activity_room(medal).and_then(|room| self.activity.get(room));
        let now = crate::model::now();
        let status = chip(live, live_color, c)
            .id(("medal-room", anchor))
            .when(anchor > 0 && !self.preview && !self.closing, |target| {
                let owner = panel.clone();
                Self::medal_link(
                    target,
                    move |cx| {
                        let _ = owner.update(cx, |p, cx| p.open_medal_room(uid, anchor, cx));
                    },
                    format!(
                        "{live}，打开 {} 的直播间",
                        crate::model::host_name(&medal.name)
                    ),
                    c,
                )
            })
            .when(medal.live == Some(1), |target| {
                target.tooltip_show_delay(ROOM_HOVER_DELAY)
            })
            .tooltip(move |window, cx| {
                // 悬停期间墙可能刚刷新。绘制提示时按主播和房间重新取值，避免继续显示旧房间的标题。
                let panel = panel.clone();
                gpui_kit::component::tooltip::Tooltip::element(move |window, cx| {
                    let hint = panel.upgrade().and_then(|panel| {
                        let panel = panel.read(cx);
                        panel
                            .view
                            .medals
                            .iter()
                            .find(|item| item.anchor == anchor && item.link_room() == room)
                            .map(|item| {
                                let mut hint =
                                    Self::medal_room_hint(item, panel.preview, &panel.logs);
                                if panel.view_mode == ViewMode::Cards
                                    && item.stream_times.last_live.is_some()
                                {
                                    hint.push('\n');
                                    hint.push_str(&stream_time_label(
                                        "最近开播",
                                        item.stream_times.last_live,
                                    ));
                                }
                                hint
                            })
                    });
                    div()
                        .max_w(
                            (cx.theme().font_size * 26.).min(window.viewport_size().width * 0.85),
                        )
                        .child(label(hint.unwrap_or_default()))
                })
                .build(window, cx)
            });
        let status_row = row()
            .flex_wrap()
            .gap_1()
            .child(status)
            .when(self.monitored.contains(medal), |row| {
                row.child(chip("已监控", c.blue, c))
            })
            .when_some(activity.filter(|a| a.red > 0 || a.anchor > 0), |row, activity| {
                let summary = activity.summary(now);
                row.child(chip(activity.label(now), c.danger, c).id(("wall-activity", anchor))
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(summary.clone()).build(window, cx)))
            })
            .when_some(activity.filter(|a| a.joined_today > 0), |row, a| {
                row.child(chip(format!("今日参与 {} · 中奖 {}", a.joined_today, a.wins_today), c.blue, c))
            })
            .child(chip(
                medal.light_label(),
                if medal.lit == Some(true) {
                    c.amber
                } else {
                    c.muted
                },
                c,
            ))
            .when(
                room == 0
                    && self
                        .room_lookup
                        .as_ref()
                        .is_some_and(|lookup| lookup.anchor == anchor),
                |row| {
                    row.child(
                        div()
                            .ml_auto()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(c.amber)
                            .child(label("正在查询房间号…")),
                    )
                },
            );
        if self.view_mode == ViewMode::Cards {
            return status_row;
        }
        let last_live = medal.stream_times.last_live;
        col().gap_1().child(status_row).child(
            div()
                .id(("medal-stream-times", anchor))
                .min_w_0()
                .text_xs()
                .text_color(c.muted)
                .child(label(stream_time_label(
                    "最后下播",
                    medal.stream_times.last_offline,
                )))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(stream_time_label(
                        "最近开播",
                        last_live,
                    ))
                    .build(window, cx)
                }),
        )
    }

    /// 不把未查、跨日或接口没有返回的任务画成零进度。
    fn medal_tasks(&self, medal: &Medal, day: u64, c: Colors) -> Option<Div> {
        // detail_verified 只控制任务能否复用，不清掉同日进度条；写后待确认时仍显示最后一次服务端数值。
        let tasks = &medal.tasks;
        let column = col().min_w_0().gap_1().text_xs().text_color(c.muted);
        if medal.task_day != day {
            return Some(column.child(label("任务进度待获取")));
        }
        if tasks == &medal::Tasks::default() {
            return Some(column.child(label("暂无可用任务")));
        }
        let rows: Vec<_> = [
            ("点赞进度", &tasks.like, c.amber, TaskProgressKind::Like),
            ("观看进度", &tasks.watch, c.blue, TaskProgressKind::Watch),
            (
                "弹幕进度",
                &tasks.danmaku,
                c.purple,
                TaskProgressKind::Danmaku,
            ),
        ]
        .into_iter()
        .filter_map(|(name, task, color, kind)| {
            let task = task.as_ref()?;
            if hide_completed_task_progress(kind, Some(task), self.hide_completed_task_progress) {
                return None;
            }
            let (value, ratio) = task_display(task);
            Some(meter(name, value, ratio, color, c))
        })
        .collect();
        // 同日确有任务对象，但所有已完成的点赞/弹幕行都被筛掉时，不创建空任务容器。
        // 跨日占位及原本全空任务的提示已在上方提前返回，仍保持其既有语义。
        let has_hidden_progress = tasks.like.as_ref().is_some_and(|task| {
            hide_completed_task_progress(
                TaskProgressKind::Like,
                Some(task),
                self.hide_completed_task_progress,
            )
        }) || tasks.danmaku.as_ref().is_some_and(|task| {
            hide_completed_task_progress(
                TaskProgressKind::Danmaku,
                Some(task),
                self.hide_completed_task_progress,
            )
        });
        if rows.is_empty() && has_hidden_progress {
            None
        } else {
            Some(column.children(rows))
        }
    }

    fn medal_detail_surface(
        &self,
        item: Stateful<Div>,
        medal: &Medal,
        c: Colors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let uid = self.view.uid;
        let anchor = medal.anchor;
        let room = medal.link_room();
        if self.preview || self.closing || uid == 0 || anchor == 0 {
            return item;
        }
        // GPUI 只在行本身聚焦时把 Enter/Space 转为点击；不能截获复选框和外链的按键。
        self.detail_focus.row(item, window, cx)
            .role(Role::Button)
            .cursor_pointer()
            .aria_label(format!(
                "查看 {} 的主播详情",
                crate::model::host_name(&medal.name)
            ))
            .focus_visible(move |style| style.border_color(c.muted))
            .on_click(cx.listener(move |panel, event, window, cx| {
                if crate::ui::detail_click(event, window, cx) {
                    panel.emit_medal_detail(uid, anchor, room, cx);
                }
            }))
    }

    fn medal_card(
        &self,
        medal: &Medal,
        day: u64,
        c: Colors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.view.selected.contains(&medal.anchor);
        let card = col();
        #[cfg(test)]
        let card = if medal.anchor == 1 {
            card.on_children_prepainted(|items, _, _| {
                DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                    bounds.insert("card", items);
                });
            })
        } else if medal.anchor == 3 {
            card.on_children_prepainted(|items, _, _| {
                DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                    bounds.insert("card-all-hidden", items);
                });
            })
        } else {
            card
        };
        card.id(("medal", medal.anchor))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .p_3()
            .gap_3()
            .bg(c.panel)
            .rounded_xl()
            .border_1()
            .border_color(if selected { c.accent } else { c.line })
            .when(!selected && self.selection.highlights.is_empty(), |d| {
                d.hover(move |s| s.bg(c.soft))
            })
            .child(self.medal_identity(medal, c, cx))
            .child(self.medal_status(medal, c, cx))
            .child(self.medal_progress(medal, day, c, cx))
            .when_some(
                self.show_task_details
                    .then(|| self.medal_tasks(medal, day, c))
                    .flatten(),
                |card, tasks| {
                    card.child(
                        tasks
                            .id(("medal-tasks", medal.anchor))
                            .mt_auto()
                            .pt_2()
                            .border_t_1()
                            .border_color(c.line),
                    )
                },
            )
            .when(self.show_task_details && !medal.note.is_empty(), |card| {
                card.child(
                    div()
                        .line_clamp(2)
                        .text_xs()
                        .text_color(if medal.note.contains("失败") {
                            c.danger
                        } else {
                            c.muted
                        })
                        .child(label(medal.note.clone())),
                )
            })
    }

    fn medal_list_row(
        &self,
        medal: &Medal,
        day: u64,
        width: f32,
        c: Colors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.view.selected.contains(&medal.anchor);
        let summary = col()
            .gap_2()
            .min_w_0()
            .child(self.medal_identity(medal, c, cx))
            .child(self.medal_status(medal, c, cx));
        let progress = self.medal_progress(medal, day, c, cx);
        // 宽度已按字号缩放还原为布局单位，窄窗改为纵向结构，沿用卡片的同一套状态和任务展示。
        let tasks = self
            .show_task_details
            .then(|| self.medal_tasks(medal, day, c))
            .flatten();
        let has_task_column = self.show_task_details && tasks.is_some();
        let content = if width >= 840. {
            let content = row().items_start().gap_5().child(summary.flex_1()).child(
                progress
                    .w(relative(if has_task_column { 0.31 } else { 0.5 }))
                    .flex_shrink_0(),
            );
            content.when_some(tasks, |row, tasks| {
                row.child(
                    tasks
                        .id(("medal-tasks", medal.anchor))
                        .w(relative(0.29))
                        .flex_shrink_0(),
                )
            })
        } else {
            let grid = div()
                .grid()
                .grid_cols(if has_task_column && width >= 490. {
                    2
                } else {
                    1
                })
                .gap_3()
                .child(progress);
            #[cfg(test)]
            let grid = if medal.anchor == 3 {
                grid.on_children_prepainted(|items, _, _| {
                    DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                        bounds.insert("list-grid-all-hidden", items);
                    });
                })
            } else {
                grid
            };
            col()
                .gap_3()
                .child(summary)
                .child(grid.when_some(tasks, |grid, tasks| {
                    grid.child(tasks.id(("medal-tasks", medal.anchor)))
                }))
        };
        #[cfg(test)]
        let content = if medal.anchor == 1 {
            content.on_children_prepainted(|items, _, _| {
                DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                    bounds.insert("list-content", items);
                });
            })
        } else if medal.anchor == 3 {
            content.on_children_prepainted(|items, _, _| {
                DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                    bounds.insert("list-content-all-hidden", items);
                });
            })
        } else {
            content
        };
        let row = col();
        #[cfg(test)]
        let row = if medal.anchor == 1 {
            row.on_children_prepainted(|items, _, _| {
                DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                    bounds.insert("list", items);
                });
            })
        } else if medal.anchor == 3 {
            row.on_children_prepainted(|items, _, _| {
                DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                    bounds.insert("list-row-all-hidden", items);
                });
            })
        } else {
            row
        };
        row.id(("medal", medal.anchor))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .p_3()
            .gap_3()
            .bg(c.panel)
            .rounded_xl()
            .border_1()
            .border_color(if selected { c.accent } else { c.line })
            .when(!selected && self.selection.highlights.is_empty(), |d| {
                d.hover(move |s| s.bg(c.soft))
            })
            .child(content)
            .when(self.show_task_details && !medal.note.is_empty(), |row| {
                let color = if medal.note.contains("失败") {
                    c.danger
                } else {
                    c.muted
                };
                row.child(
                    div()
                        .text_xs()
                        .text_color(color)
                        .child(label(medal.note.clone())),
                )
            })
    }

    // 分类或搜索会改变各行对应的主播，原来的滚动位置和框选起点随之失效。仅切换高亮时无需重排。
    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        self.feed_hovered.set(None);
        self.scroll.top();
        self.selection.cancel_drag();
        self.publish_filters(cx);
    }

    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scroll.top();
        self.selection.cancel_drag();
        self.search.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn publish_filters(&self, cx: &mut Context<Self>) {
        // 将显示偏好交给父窗口保存；它们不属于账号勋章缓存，也不会提交当前勾选或改写正在运行的名单。
        if self.restore_busy {
            return;
        }
        cx.emit(MedalFilters {
            filter: self.filter,
            task_scope: self.task_scope,
            search: self.search.read(cx).value().to_string(),
            highlights: self.selection.highlights.clone(),
            show_task_details: self.show_task_details,
            hide_completed_task_progress: self.hide_completed_task_progress,
        });
        cx.notify();
    }

    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode != mode {
            self.feed_hovered.set(None);
            self.view_mode = mode;
            self.scroll.top();
            self.selection.cancel_drag();
            cx.emit(ViewModeChanged(mode));
            cx.notify();
        }
    }

    fn set_show_task_details(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_task_details != show {
            self.show_task_details = show;
            self.selection.cancel_drag();
            self.publish_filters(cx);
        }
    }
    fn set_hide_completed_task_progress(&mut self, hide: bool, cx: &mut Context<Self>) {
        if self.hide_completed_task_progress != hide {
            self.hide_completed_task_progress = hide;
            self.selection.cancel_drag();
            self.publish_filters(cx);
        }
    }
    fn wall_summary(
        &self,
        selected: usize,
        saved: usize,
        live: usize,
        no_feed: usize,
        c: Colors,
    ) -> Div {
        let mut bar = row().flex_wrap().gap_2().items_center();
        bar = bar.child(
            div()
                .min_w_0()
                .font_weight(FontWeight::SEMIBOLD)
                .child(label(if self.view.account.is_empty() {
                    "当前账号勋章墙".into()
                } else {
                    self.view.account.clone()
                })),
        );
        bar = bar.child(chip(format!("勋章 {}", self.view.medals.len()), c.muted, c));
        bar = bar.child(chip(format!("已选 {selected}"), c.accent, c));
        bar = bar.child(chip(format!("已保存 {saved}"), c.muted, c));
        bar = bar.child(chip(format!("直播中 {live}"), c.green, c));
        bar = bar.child(chip(format!("今日未获取 {no_feed}"), c.amber, c));
        measured_group("header-summary", bar)
    }

    fn wall_actions(
        &self,
        disabled: bool,
        tasks_disabled: bool,
        c: Colors,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut bar = row().flex_wrap().items_center().gap_2();
        bar = bar.child(label("常用操作").text_xs().text_color(c.muted));
        let refresh = Button::new("medal-refresh")
            .small()
            .icon(IconName::RefreshCw)
            .label("刷新")
            .accessibility_label("刷新勋章墙")
            .tooltip(
                "更新勋章和直播状态，保留仍在墙上的主播勾选。\n要看每日进度，请点「查询任务」。",
            )
            .disabled(disabled)
            .on_click(cx.listener(|panel, _, _, cx| {
                panel.start(Action::Refresh, None, cx);
            }));
        bar = bar.child(refresh);
        let progress = Button::new("medal-progress")
            .small()
            .icon(IconName::Activity)
            .label("查询任务")
            .tooltip("读取任务范围内已选主播的点赞、观看和弹幕进度。\n只查询，不会点赞或发弹幕。")
            .disabled(tasks_disabled)
            .on_click(cx.listener(|panel, _, _, cx| panel.start_selected(Action::Progress, cx)));
        bar = bar.child(progress);
        let like = Button::new("medal-like")
            .small()
            .icon(IconName::ThumbsUp)
            .label("点赞所选直播")
            .tooltip("仅为任务范围内已勾选且正在直播的主播点赞，跳过已完成的任务。")
            .disabled(tasks_disabled)
            .on_click(cx.listener(|panel, _, _, cx| panel.start_selected(Action::Like, cx)));
        bar = bar.child(like);
        if !self.closing
            && !self.restore_busy
            && self
                .runner
                .as_ref()
                .is_some_and(|runner| runner.can_control(&self.state.lock().unwrap()))
        {
            let pause = Button::new("medal-pause")
                .small()
                .label(if self.view.paused { "继续" } else { "暂停" })
                .tooltip(if self.view.paused {
                    "接着执行本批任务，继续上次剩余的等待时间。"
                } else {
                    "暂停本批勋章任务并保留进度。抽奖监控继续运行。"
                })
                .on_click(cx.listener(|panel, _, _, cx| panel.toggle_pause(cx)));
            let stop = Button::new("medal-stop")
                .small()
                .label("停止")
                .tooltip("取消本批未发送的请求，等待已发送的请求返回。\n想稍后继续同一批，请点「暂停」。")
                .on_click(cx.listener(|panel, _, _, cx| panel.stop(cx)));
            bar = bar.child(row().gap_1().child(pause).child(stop));
        }
        measured_group("header-actions", bar)
    }

    fn wall_task_row(
        &self,
        visible_selected: usize,
        hidden_selected: usize,
        disabled: bool,
        danmaku_disabled: bool,
        c: Colors,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut bar = row().flex_wrap().items_center().gap_2();
        let scope = self.scope_controls(visible_selected, hidden_selected, c, cx);
        bar = bar.child(measured_group("header-scope", scope));
        let mut danmaku = row().flex_1().min_w(px(360.)).flex_wrap().gap_2();
        danmaku = danmaku.child(label("任务弹幕").text_xs().text_color(c.muted));
        danmaku = danmaku.child(
            div().flex_1().min_w(px(180.)).child(
                Input::new(&self.message)
                    .small()
                    .aria_label("任务弹幕内容")
                    .disabled(disabled),
            ),
        );
        let send = Button::new("medal-send")
            .small()
            .icon(IconName::Send)
            .label("预览任务弹幕")
            .tooltip("预览全部已勾选主播中符合条件的未开播或轮播名单，不受当前筛选和搜索限制。确认后才按任务缺口逐条发送。")
            .disabled(danmaku_disabled)
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.preview_danmaku(window, cx);
            }));
        danmaku = danmaku.child(send);
        bar = bar.child(measured_group("header-danmaku", danmaku));
        bar
    }

    fn wall_auto(&self, locked: bool, saved: usize, c: Colors, cx: &mut Context<Self>) -> Div {
        let mut bar = row()
            .flex_wrap()
            .gap_2()
            .items_center()
            .text_sm()
            .border_t_1()
            .border_color(c.line)
            .pt_1();
        bar = bar.child(label("自动任务").text_xs().text_color(c.muted));
        let auto_like = Checkbox::new("medal-auto-like")
            .small()
            .label("进入或查到开播时自动点赞")
            .checked(self.view.auto_like_enabled())
            .tooltip("仅对本账号已保存的主播生效。查询到最新开播状态或进入勋章墙时，跳过今日已完成的点赞。30 秒内重复进入不触发。")
            .disabled(locked || self.preview || saved == 0)
            .on_change(cx.listener(|panel, value: &bool, _, cx| panel.set_options(*value, panel.view.sync_details, cx)));
        bar = bar.child(auto_like);
        let sync = Checkbox::new("medal-sync-details")
            .small()
            .label("刷新时同步明细")
            .checked(self.view.sync_details)
            .tooltip("刷新时查询全部已勾选且上次储存亲密度大于 0 的主播，不受手动任务范围限制。")
            .disabled(locked || self.preview)
            .on_change(cx.listener(|panel, value: &bool, _, cx| {
                panel.set_options(panel.view.auto_like, *value, cx)
            }));
        bar = bar.child(sync);
        let danmaku = Checkbox::new("medal-auto-danmaku")
            .small()
            .label("自动弹幕")
            .checked(self.view.auto_danmaku_enabled)
            .tooltip("开启即保存弹幕和时长。下次启动、北京时间跨天或观测到新下播后，离线满指定时长再核对任务并自动发送，无需逐次确认。关闭不保存草稿。")
            .disabled(locked || self.preview || (saved == 0 && !self.view.auto_danmaku_enabled))
            .on_change(cx.listener(|panel, value: &bool, _, cx| {
                if *value { panel.save_danmaku_options(true, cx); }
                else { panel.save_change(CacheChange::DisableDanmaku, cx); }
            }));
        let settings = row()
            .items_center()
            .flex_wrap()
            .gap_1()
            .child(danmaku)
            .child(label("离线满"))
            .child(
                div().w(px(68.)).child(
                    Input::new(&self.danmaku_offline)
                        .small()
                        .aria_label("自动弹幕离线时长（分钟）")
                        .disabled(locked || self.preview),
                ),
            )
            .child(label("分钟"));
        let save = Button::new("medal-save-danmaku")
            .small()
            .label("保存弹幕设置")
            .tooltip("保存当前弹幕内容、离线阈值和自动弹幕开关；关闭自动弹幕也允许保存。")
            .disabled(locked || self.preview)
            .on_click(cx.listener(|panel, _, _, cx| {
                panel.save_danmaku_options(panel.view.auto_danmaku_enabled, cx);
            }));
        bar = bar.child(settings.child(save));
        measured_group("header-auto", bar)
    }

    fn wall_stats(&self, c: Colors) -> Option<Div> {
        let stats = &self.view.stats;
        if stats.write_kind.is_empty() {
            return None;
        }
        let unit = if stats.write_kind == "弹幕" {
            "条"
        } else {
            "次"
        };
        let unknown = stats.sent.saturating_sub(stats.accepted + stats.rejected);
        let mut bar = row().flex_wrap().gap_2().items_center();
        bar = bar.child(label("本轮执行").text_xs().text_color(c.muted));
        bar = bar.child(chip(
            format!("{}尝试 {}{unit}", stats.write_kind, stats.sent),
            c.blue,
            c,
        ));
        if stats.accepted > 0 {
            bar = bar.child(chip(format!("接受 {}{unit}", stats.accepted), c.green, c));
        }
        if stats.rejected > 0 {
            bar = bar.child(chip(format!("拒绝 {}{unit}", stats.rejected), c.danger, c));
        }
        if unknown > 0 {
            bar = bar.child(chip(format!("结果未知 {unknown}{unit}"), c.amber, c));
        }
        if stats.confirmed > 0 {
            bar = bar.child(chip(
                format!("提交后确认完成 {} 位", stats.confirmed),
                c.accent,
                c,
            ));
        }
        if stats.already_done > 0 {
            bar = bar.child(chip(
                format!("原已完成 {} 位", stats.already_done),
                c.muted,
                c,
            ));
        }
        if stats.missing_task > 0 {
            bar = bar.child(chip(
                format!("无对应任务 {} 位", stats.missing_task),
                c.muted,
                c,
            ));
        }
        if stats.missing_room > 0 {
            bar = bar.child(chip(
                format!("缺房间号 {} 位", stats.missing_room),
                c.muted,
                c,
            ));
        }
        Some(measured_group("header-stats", bar))
    }

    fn open_batch_log(&self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::WindowExt as _;
        if self.suspended || self.closing || self.restore_busy || window.has_active_dialog(cx) {
            return;
        }
        let Some(log) = self.batch_log.clone() else {
            return;
        };
        let rows = RefCell::new(crate::ui_scroll::LazyRows::<usize>::default());
        let previous_end = Cell::new(0usize);
        window.open_dialog(cx, move |dialog, window, cx| {
            let c = Colors::new(cx);
            let font = cx.theme().font_size;
            let range = log.range();
            let count = range.len();
            let end = range.end;
            let old_end = previous_end.replace(end);
            let mut rows = rows.borrow_mut();
            // 顶部跟随最新消息；用户向下翻阅时，新增记录不挤走正在阅读的行。
            rows.remember(|index| old_end.checked_sub(index + 1));
            rows.prepare_anchored(count, 1, font * 2.5, |id, _| end.checked_sub(id + 1));
            let lines = log.clone();
            let list = rows.render(move |index, _, _| {
                let id = end - index - 1;
                let Some(line) = lines.line(id) else {
                    return div().into_any_element();
                };
                let (time, message) = crate::logging::split_log_line(&line).unwrap_or(("", &line));
                row()
                    .id(("medal-log-line", id))
                    .items_start()
                    .gap_2()
                    .py_1()
                    .text_sm()
                    .child(
                        label_with_id("time", time.to_owned())
                            .text_xs()
                            .text_color(c.muted)
                            .flex_shrink_0(),
                    )
                    .child(
                        label_with_id("message", message.to_owned())
                            .min_w_0()
                            .flex_1()
                            .text_color(c.ink),
                    )
                    .into_any_element()
            });
            let summary = if range.start == 0 {
                format!("共 {count} 条")
            } else {
                format!("仅保留最近 {count} 条")
            };
            let height =
                (font * 2.5 * count.clamp(3, 12) as f32).min(window.viewport_size().height * 0.52);
            let footer = row().justify_end().child(
                Button::new("medal-log-close")
                    .label("关闭")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            );
            dialog
                .title("本次运行日志")
                .width((font * 50.).min(window.viewport_size().width * 0.9))
                .child(
                    label(format!("{summary} · 最新在前"))
                        .text_xs()
                        .text_color(c.muted),
                )
                .child(
                    crate::ui_scroll::with_vertical_scrollbar(
                        "medal-log",
                        "medal-log-scrollbar",
                        &rows.state,
                        list,
                    )
                    .flex_none()
                    .h(height),
                )
                .footer(measured_group("medal-log-footer", footer))
        });
    }

    fn wall_status(&self, status: &str, busy: bool, c: Colors, cx: &mut Context<Self>) -> Div {
        let text = if self.view.paused {
            format!("已暂停 · {status}")
        } else {
            status.to_owned()
        };
        #[cfg(test)]
        TIMER_TEST_STATUS.with_borrow_mut(|slot| *slot = Some(text.clone()));
        // 保存设置、打开房间等临时反馈不是任务进度，仍可用独立入口回看最近一轮。
        let has_log = self.batch_log.is_some();
        let clickable =
            has_log && self.saving.is_none() && self.view.batch_timer != Default::default();
        let status = div()
            .id("medal-batch-status")
            .min_w_0()
            .flex_1()
            .text_xs()
            .text_color(if self.view.cached_at.is_some() {
                c.amber
            } else if !busy && self.view.refreshed_at == 0 {
                c.danger
            } else {
                c.blue
            })
            .when(clickable, |target| {
                target
                    .role(Role::Button)
                    .aria_label("查看本次运行日志")
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .focus_visible(|s| s.underline())
                    .on_click(cx.listener(|panel, event, window, cx| {
                        if crate::ui::detail_click(event, window, cx) {
                            panel.open_batch_log(window, cx);
                        }
                    }))
            })
            .child(label(text).when(clickable, |text| text.cursor_pointer()));
        measured_group(
            "header-status",
            row().gap_2().child(status).when(has_log, |bar| {
                bar.child(
                    Button::new("medal-run-log")
                        .small()
                        .compact()
                        .link()
                        .label("查看日志")
                        .tooltip("查看本次勋章任务的运行日志")
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel.open_batch_log(window, cx)
                        })),
                )
            }),
        )
    }

    fn wall_filter_card(
        &self,
        visible: &[usize],
        mode: ViewMode,
        locked: bool,
        c: Colors,
        cx: &mut Context<Self>,
    ) -> Div {
        let total = visible.len();
        let display_toggle = div().flex_shrink_0().child(
            Checkbox::new("medal-show-task-details")
                .small()
                .label("显示任务进度与提示")
                .checked(self.show_task_details)
                .on_change(cx.listener(|panel, value: &bool, _, cx| {
                    panel.set_show_task_details(*value, cx);
                })),
        );
        let completed_toggle = div().flex_shrink_0().child(
            Checkbox::new("medal-hide-completed-task-progress")
                .small()
                .label("隐藏已完成的点赞和弹幕进度")
                .checked(self.hide_completed_task_progress)
                .on_change(cx.listener(|panel, value: &bool, _, cx| {
                    panel.set_hide_completed_task_progress(*value, cx);
                })),
        );
        #[cfg(test)]
        let display_toggle = display_toggle.on_children_prepainted(|items, _, _| {
            DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                bounds.insert("toggle", items);
            });
        });
        #[cfg(test)]
        let completed_toggle = completed_toggle.on_children_prepainted(|items, _, _| {
            DETAIL_TEST_BOUNDS.with_borrow_mut(|bounds| {
                bounds.insert("hide-completed-toggle", items);
            });
        });
        let mut filters = row().flex_shrink_0().flex_wrap().gap_2();
        filters = filters.child(label("筛选").text_xs().text_color(c.muted));
        for (filter, title) in Filter::ALL.into_iter() {
            let button = c
                .segment(
                    Button::new(("medal-filter", filter as usize)),
                    self.filter == filter,
                )
                .compact()
                .label(title)
                .tooltip(match filter {
                    Filter::All => "取消分类限制，保留搜索词和勾选。",
                    Filter::Selected => {
                        "查看勾选的主播。清空搜索词并取消监控筛选可核对完整任务名单。"
                    }
                    Filter::Live => "显示上次更新时正在直播的主播。筛选不改变勾选。",
                    Filter::NoFeed => {
                        "今天还没查到亲密度增长的主播也会列在这里。\n任务已完成不代表已获得亲密度。"
                    }
                    Filter::Lit => "显示已点亮的勋章。点亮状态与今天是否获得亲密度分开统计。",
                })
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.filter = filter;
                    panel.filter_changed(cx);
                }));
            filters = filters.child(button);
        }
        let mut monitor = row()
            .flex_wrap()
            .gap_1()
            .child(label("监控配置").text_xs().text_color(c.muted));
        for (mode, title) in [
            (MonitorFilter::All, "不限"),
            (MonitorFilter::Added, "已添加"),
            (MonitorFilter::Missing, "未添加"),
        ] {
            let active = self.monitor_filter == mode;
            monitor = monitor.child(c.segment(Button::new(("medal-monitor-filter", mode as usize)), active)
                .compact().label(title)
                .tooltip("已监控表示已添加到监控配置，不代表正在运行。未匹配到配置的勋章归入未添加。")
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.monitor_filter = mode;
                    panel.filter_changed(cx);
                })));
        }
        let mut activity = row().flex_wrap().gap_1()
            .child(label("红包与活动").text_xs().text_color(c.muted));
        for (mode, title) in [
            (ActivityFilter::All, "不限活动"),
            (ActivityFilter::Active, "有活动"),
            (ActivityFilter::Red, "有红包"),
            (ActivityFilter::Anchor, "有天选"),
            (ActivityFilter::UnjoinedRed, "未提交红包"),
            (ActivityFilter::Soon, "1分钟内开奖"),
            (ActivityFilter::JoinedToday, "今日参与"),
            (ActivityFilter::WonToday, "今日中奖"),
            (ActivityFilter::Incomplete, "任务未完成"),
        ] {
            let active = self.activity_filter == mode;
            activity = activity.child(c.segment(Button::new(("medal-activity-filter", mode as usize)), active)
                .compact().label(title)
                .tooltip("仅按当前账号本地活动工作集筛选；不代表参与资格，也不会改变勋章任务勾选。")
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.activity_filter = mode;
                    panel.filter_changed(cx);
                })));
        }
        filters = filters.child(monitor).child(activity).child(
            label(format!("显示 {total} / {}", self.view.medals.len()))
                .ml_auto()
                .text_xs()
                .text_color(c.muted),
        );
        let mut card = c.panel_frame(col()).flex_shrink_0().gap_1().p_2();
        card = card.child(filters);
        card = card.child(
            self.highlight_controls(c, locked, cx)
                .child(display_toggle.ml_auto())
                .child(completed_toggle),
        );
        let mut controls = row().flex_shrink_0().flex_wrap().gap_2();
        controls = controls.child(
            div().flex_1().min_w(px(160.)).child(
                Input::new(&self.search)
                    .small()
                    .aria_label("搜索勋章墙")
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).size_4()),
            ),
        );
        let select = Button::new("medal-select-visible")
            .small()
            .compact()
            .label("全选当前")
            .tooltip("勾选符合当前分类和搜索条件的所有主播，包括屏幕下方的结果。\n保留其他勾选。")
            .disabled(locked || total == 0)
            .on_click(cx.listener(|p, _, _, cx| p.select_visible(true, cx)));
        let deselect = Button::new("medal-deselect-visible")
            .small()
            .compact()
            .label("取消当前")
            .tooltip("取消勾选当前分类和搜索结果中的所有主播。其他勾选保持不变。")
            .disabled(locked || total == 0)
            .on_click(cx.listener(|p, _, _, cx| p.select_visible(false, cx)));
        let save = Button::new("medal-save-selection")
            .small()
            .primary()
            .icon(IconName::Save)
            .label("保存选择")
            .tooltip("记住本账号的全部勾选，下次打开时恢复。\n保存空名单后，下次也不会自动勾选直播中的主播。")
            .disabled(locked)
            .on_click(cx.listener(|p, _, _, cx| p.save_selection(cx)));
        controls = controls.child(
            row()
                .flex_wrap()
                .gap_1()
                .child(select)
                .child(deselect)
                .child(save),
        );
        let view_switch = ui_layout::view_switch(
            "medal-view-mode",
            mode,
            cx,
            cx.listener(|panel, mode: &ViewMode, _, cx| panel.set_view_mode(*mode, cx)),
        );
        controls = controls.child(view_switch);
        card.child(controls)
    }

    fn wall_empty(&self, c: Colors, cx: &mut Context<Self>) -> Div {
        let mut empty = c
            .panel_frame(col())
            .items_center()
            .p_5()
            .gap_2()
            .text_center()
            .text_color(c.muted);
        empty = empty.child(c.empty_icon(IconName::Gift));
        empty = empty.child(label(empty_message(&self.view)));
        if !self.view.medals.is_empty() {
            let reset = Button::new("medal-reset-filter")
                .small()
                .link()
                .label("清空搜索和筛选")
                .on_click(cx.listener(|panel, _, window, cx| {
                    panel.filter = Filter::All;
                    panel.monitor_filter = MonitorFilter::All;
                    panel.activity_filter = ActivityFilter::All;
                    panel
                        .search
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    panel.filter_changed(cx);
                }));
            empty = empty.child(reset);
        }
        empty
    }

    fn wall_header(&self, visible: &[usize], day: u64, c: Colors, cx: &mut Context<Self>) -> Div {
        // 运行与保存共同锁住任务/选择操作；筛选和高亮仍可用于查看，已启动目标由 TaskTargets 固定。
        let busy = self.busy();
        let disabled = self.operations_blocked() || self.preview;
        let locked = self.operations_blocked() || self.view.refreshed_at == 0;
        let now = crate::model::now();
        let live = self
            .view
            .medals
            .iter()
            .filter(|m| m.live == Some(1))
            .count();
        let no_feed = self
            .view
            .medals
            .iter()
            .filter(|m| !m.got_feed_today(day))
            .count();
        let saved = self
            .view
            .saved_selection
            .as_ref()
            .map_or(0, |ids| ids.len());
        let selected = self.view.selected.len();
        // 这里的筛选结果包括屏幕外的行。切换范围不改变草稿，保存时仍保存全部勾选。
        let visible_selected = visible
            .iter()
            .filter(|&&i| self.view.selected.contains(&self.view.medals[i].anchor))
            .count();
        let hidden_selected = selected.saturating_sub(visible_selected);
        let (tasks_disabled, danmaku_disabled) = task_buttons_disabled(
            self.task_scope,
            locked || self.preview,
            selected,
            visible_selected,
        );
        let status = match self.view.cached_at {
            _ if self.saving.is_some() => "正在保存本地勋章设置…".to_owned(),
            Some(time) => format!("{} · {}", cache_label(time, now), self.view.status_text()),
            None => self.view.status_text(),
        };
        let mut card = c.panel_frame(col()).flex_shrink_0().px_3().py_2().gap_1();
        card = card.child(self.wall_summary(selected, saved, live, no_feed, c));
        card = card.child(self.wall_actions(disabled, tasks_disabled, c, cx));
        card = card.child(self.wall_task_row(
            visible_selected,
            hidden_selected,
            disabled,
            danmaku_disabled,
            c,
            cx,
        ));
        card = card.child(self.wall_auto(locked, saved, c, cx));
        if let Some(stats) = self.wall_stats(c) {
            card = card.child(stats);
        }
        card = card.child(self.wall_status(&status, busy, c, cx));
        let mut page = col()
            .w_full()
            .pb_2()
            .flex_shrink_0()
            .text_color(c.ink)
            .gap_1();
        page = page.child(card);
        page = page.child(self.wall_filter_card(visible, self.view_mode, locked, c, cx));
        if visible.is_empty() {
            page = page.child(self.wall_empty(c, cx));
        }
        page
    }

    fn wall_footer(&self, c: Colors, cx: &mut Context<Self>) -> Div {
        let locked = self.operations_blocked() || self.view.refreshed_at == 0;
        col().w_full().pt_2().text_color(c.ink)
            .child(
                row()
                    .flex_shrink_0()
                    .flex_wrap()
                    .justify_between()
                    .child(div().text_xs().text_color(c.muted).child(label(
                        "已完成任务自动跳过；弹幕按缺口发送，观看以官方进度为准。",
                    )))
                    .child(
                        Button::new("medal-clear-cache")
                            .small()
                            .ghost()
                            .label("清除亲密度观测")
                            .tooltip("本地进度有误时，可清除本账号所有勋章的亲密度观测和任务备注。\n任务进度会变为待获取，点「查询任务」可更新所选主播。\n保留勾选，不影响 B 站亲密度和任务进度。")
                            .tooltip_placement(gpui_kit::component::Placement::Top)
                            .disabled(locked || self.view.medals.is_empty())
                            .on_click(cx.listener(|panel, _, _, cx| panel.clear_observations(cx))),
                    ),
            )
    }
}

impl Render for MedalPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::new(cx);
        let locked = self.operations_blocked() || self.view.refreshed_at == 0;
        // 同一帧的筛选、高亮和进度条共用一个北京时间日期，避免零点前后各行判断不一致。
        let day = medal::beijing_day(crate::model::now());
        let visible = self.visible_indices(cx, day);
        let selection_rows = visible.clone();
        if locked || visible.is_empty() {
            self.selection.cancel_drag();
        }
        let scale = f32::from(window.rem_size()) / 16.;
        let measured = f32::from(self.scroll.state.viewport_bounds().size.width);
        let width = if measured > 0. {
            measured
        } else {
            // 首帧估算需扣除轨道留白，后续实测宽度已排除它。
            (ui_layout::content_width(f32::from(window.viewport_size().width), scale, false) - 12.)
                .max(0.) * scale
        };
        let mode = self.view_mode;
        let (columns, height) = match mode {
            ViewMode::Cards => (
                ui_layout::card_columns(width, scale, 288., 6),
                if self.show_task_details { 320. } else { 220. },
            ),
            ViewMode::List => (
                1,
                match (width / scale >= 840., self.show_task_details) {
                    (true, true) => 144.,
                    (true, false) => 120.,
                    (false, true) => 250.,
                    (false, false) => 190.,
                },
            ),
        };
        let rows = self
            .scroll
            .prepare(visible.len(), columns, px(height * scale), true);
        // 框选依赖实际绘制出来的卡片边界。头像预取还会覆盖测高缓冲行，两者在本帧分别收集。
        let hits = medal_selection::RowHits::default();
        let measured_rows = hits.clone();
        let wanted = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let row_sources = wanted.clone();
        // 操作区、数据和页尾共享可变行高的视口，窄窗口也能滚动到最后一个按钮。
        let content = self
            .scroll
            .render(cx.processor(move |panel, index: usize, window, cx| {
                if index == 0 {
                    return panel.wall_header(&visible, day, c, cx).into_any_element();
                }
                if index > rows {
                    return panel.wall_footer(c, cx).into_any_element();
                }
                let range = crate::ui_scroll::row_range(index - 1, columns, visible.len());
                let medals = &visible[range];
                for &i in medals {
                    let medal = &panel.view.medals[i];
                    if panel.preview {
                        panel
                            .preview_avatars
                            .entry(medal.anchor)
                            .or_insert_with(|| {
                                Arc::new(Image::from_bytes(
                                    ImageFormat::Png,
                                    medal_avatar::preview_png(medal.anchor),
                                ))
                            });
                    } else if !panel.closing && !panel.restore_busy {
                        if let Some(source) = panel.avatar_sources.get(&medal.anchor) {
                            row_sources.borrow_mut().push(source.clone());
                        }
                    }
                }
                panel
                    .selectable_row(index, medals, locked, measured_rows.clone(), cx)
                    .w_full()
                    .text_color(c.ink)
                    .when(mode == ViewMode::Cards, |row| {
                        row.grid()
                            .grid_cols(columns)
                            .gap_3()
                            .when(index < rows, |row| row.pb_3())
                    })
                    .when(mode == ViewMode::List, |row| row.flex().flex_col().pb_3())
                    .children(medals.iter().map(|&i| {
                        #[cfg(test)]
                        crate::ui_scroll::BUILT_ITEMS.with(|count| count.set(count.get() + 1));
                        let medal = &panel.view.medals[i];
                        let item = match mode {
                            ViewMode::Cards => panel.medal_card(medal, day, c, cx),
                            ViewMode::List => {
                                panel.medal_list_row(medal, day, width / scale, c, cx)
                            }
                        };
                        let item = panel.medal_detail_surface(item, medal, c, window, cx);
                        panel.highlight_medal(item, medal, day, c)
                    }))
                    .into_any_element()
            }));
        // 在列表完成本帧测量后一次交付当前行，包含有限的测高缓冲行。
        let submit = cx.processor(move |panel, (), _, _| {
            if panel.restore_busy {
                return;
            }
            if let Some(cache) = &mut panel.avatars {
                panel.avatar_retry = !cache.viewport(wanted.take());
            }
        });
        let content = div()
            .size_full()
            .child(content)
            .on_children_prepainted(move |_, window, cx| submit((), window, cx));
        let viewport = crate::ui_scroll::page_viewport(
            "medal-viewport",
            "medal-scrollbar",
            &self.scroll.state,
            content,
        )
        .child(crate::ui_scroll::viewport_corners(Some(c.bg)).right_3());
        self.selection_overlay(viewport, hits, selection_rows, columns, c, cx)
            .h_full()
    }
}

#[cfg(test)]
#[path = "medal_feed_display_tests.rs"]
mod medal_feed_display_tests;

#[cfg(test)]
#[path = "medal_completed_tasks_tests.rs"]
mod medal_completed_tasks_tests;

#[cfg(test)]
#[path = "medal_timer_tests.rs"]
mod medal_timer_tests;

#[cfg(test)]
mod tests {
    // 用克隆计数、指针身份及真实临时数据库补充行为断言，防止“结果正确但每次重建整墙”或保存覆盖实时状态。
    use super::{
        auto_refresh_due, cache_label, empty_message, medal, progress_ratio, stored_progress,
        task_display, MedalState,
    };

    #[test]
    fn danmaku_preview_uses_all_selected_but_respects_common_locks() {
        use super::{task_buttons_disabled, TaskScope::*};
        assert_eq!(task_buttons_disabled(Filtered, false, 2, 0), (true, false));
        assert_eq!(task_buttons_disabled(Filtered, false, 2, 1), (false, false));
        assert_eq!(
            task_buttons_disabled(AllSelected, false, 2, 0),
            (false, false)
        );
        for scope in [Filtered, AllSelected] {
            assert_eq!(task_buttons_disabled(scope, true, 2, 2), (true, true));
            assert_eq!(task_buttons_disabled(scope, false, 0, 0), (true, true));
        }
    }

    #[test]
    #[ignore = "需 Windows 图形环境；单独运行，使用预览账号和内存通道，不访问业务数据"]
    fn hidden_restore_drains_save_without_starting_work_and_reloads_medal_preferences() {
        use super::{CacheChange, CacheSave, Filter, MedalPanel, TaskScope, ViewMode};
        use crate::{
            account::Account, model::Config, room_open::RoomOpener, ui_layout::Preferences,
        };
        use gpui_kit::{AppContext, WindowOptions};
        use std::{cell::Cell, rc::Rc};
        let done = Rc::new(Cell::new(false));
        let completed = done.clone();
        gpui_kit::application()
            .with_assets(gpui_kit::assets::AllAssets)
            .run(move |cx| {
                gpui_kit::init(cx);
                let open = gpui_kit::open_window(
                    WindowOptions {
                        show: false,
                        focus: false,
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        cx.new(|cx| {
                            MedalPanel::new(
                                Default::default(),
                                Rc::new(Account::new(true, &Config::default())),
                                true,
                                &Preferences::default(),
                                &RoomOpener::default(),
                                window,
                                cx,
                            )
                        })
                    },
                );
                cx.spawn(async move |cx| {
                    let (handle, panel) = open.await.unwrap();
                    handle
                        .update(cx, |_, window, cx| {
                            panel.update(cx, |panel, cx| {
                                panel.tick(window, cx, true);
                                panel.state.lock().unwrap().refreshed_at = 0; // 即使回归也不能让测试写入真实目录。
                                let (tx, reply) = std::sync::mpsc::channel();
                                panel.saving = Some(CacheSave {
                                    change: CacheChange::RoomLinks,
                                    reply,
                                });
                                panel.rooms_dirty = true;
                                panel.times_dirty = true;
                                panel.set_restore_busy(true);
                                panel.tick(window, cx, false);
                                assert!(panel.busy());
                                tx.send(Ok(MedalState::default())).unwrap();
                                panel.tick(window, cx, true);
                                assert!(!panel.busy() && panel.operations_blocked());
                                assert!(panel.rooms_dirty && panel.times_dirty && panel.suspended);
                                assert!(panel.wall_updates.is_none() && panel.avatars.is_none());
                                let mut preferences = Preferences::default();
                                preferences.medals = ViewMode::List;
                                let filters = &mut preferences.medal_filters;
                                filters.search = "恢复筛选".into();
                                filters.filter = Filter::Live;
                                filters.task_scope = TaskScope::Filtered;
                                filters.highlights = vec![Filter::Selected, Filter::NoFeed];
                                filters.show_task_details = false;
                                filters.hide_completed_task_progress = true;
                                let mut config = Config::default();
                                config.room_open_mode = "pilinara".into();
                                let opener = RoomOpener::from_config(&config);
                                panel
                                    .reset_with_preferences(
                                        &preferences,
                                        opener.clone(),
                                        window,
                                        cx,
                                    )
                                    .unwrap();
                                assert!(
                                    !panel.rooms_dirty && !panel.times_dirty && panel.restore_busy
                                );
                                assert_eq!(panel.search.read(cx).value().as_str(), "恢复筛选");
                                assert_eq!(
                                    panel.selection.highlights,
                                    preferences.medal_filters.highlights
                                );
                                assert_eq!(
                                    (panel.filter, panel.task_scope, panel.view_mode),
                                    (Filter::Live, TaskScope::Filtered, ViewMode::List)
                                );
                                assert!(
                                    !panel.show_task_details && panel.hide_completed_task_progress
                                );
                                assert_eq!(panel.room_opener, opener);
                                panel.set_restore_busy(false);
                                assert!(!panel.operations_blocked());
                            })
                        })
                        .unwrap();
                    completed.set(true);
                    handle
                        .update(cx, |_, window, _| window.remove_window())
                        .unwrap();
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        assert!(done.get());
    }

    #[test]
    fn stream_time_text_marks_local_observation_and_unknown_time() {
        assert_eq!(
            super::stream_time_label("最后下播", None),
            "最后下播（最近一次本机观测，不含完整历史）：尚未记录"
        );
        assert_eq!(
            super::stream_time_label("最后下播", Some(0)),
            "最后下播（最近一次本机观测，不含完整历史）：尚未记录"
        );
        let text = super::stream_time_label("最后下播", Some(1_700_000_000));
        assert!(text.starts_with("最后下播（最近一次本机观测，不含完整历史）："));
        assert!(!text.contains("尚未记录"));
    }

    #[test]
    fn activity_filters_share_room_identity_and_expire_without_reindexing_names() {
        use super::{ActivityFilter, Filter, Medal, MonitorFilter, MonitoredRooms, SearchCache};
        use crate::{model::RoomSnapshot, record::Record, room_activity::ActivityIndex};
        let view = MedalState {
            medals: vec![
                Medal { anchor: 9, live: Some(1), ..Default::default() },
                Medal { anchor: 99, room: 42, ..Default::default() },
                Medal { anchor: 100, room: 7, ..Default::default() },
            ],
            selected: [9, 99].into(),
            ..Default::default()
        };
        let mut rooms = MonitoredRooms::default();
        rooms.sync_identities(&[7], &[RoomSnapshot { source: 7, id: 42, anchor: 9, ..Default::default() }]);
        rooms.rebuild(&view.medals);
        assert_eq!(rooms.activity_room(&view.medals[0]), Some(42));
        assert_eq!(rooms.activity_room(&view.medals[1]), None);
        assert_eq!(rooms.activity_room(&view.medals[2]), None);
        let now = crate::model::now();
        let index = ActivityIndex::build(&[Record { uid: 1, room: 42, id: 5, kind: "red".into(),
            status: "found".into(), end: now + 60, updated: now, title: String::new(), detail: String::new(), info: Default::default() }], 1, now);
        assert!(ActivityFilter::Soon.matches(&view.medals[0], index.get(42), 1, now));
        assert!(!ActivityFilter::Soon.matches(&view.medals[0], index.get(42), 1, now + 60));
        let mut search = SearchCache::default();
        for filter in [ActivityFilter::Red, ActivityFilter::UnjoinedRed] {
            assert_eq!(*search.filtered_activity(&view, Filter::Live, 1, " 9 ", MonitorFilter::Added,
                &rooms, filter, 1, &index), [0]);
        }
        assert!(search.filtered_activity(&view, Filter::Live, 1, "9", MonitorFilter::Added,
            &rooms, ActivityFilter::UnjoinedRed, 2, &ActivityIndex::default()).is_empty());
        assert_eq!(search.indexed_rows, 3);
        assert_eq!(view.selected.len(), 2);
    }

    #[test]
    fn configured_rooms_match_sources_and_confirmed_hosts_without_changing_selection() {
        use super::{Filter, Medal, MonitorFilter::*, MonitoredRooms, SearchCache};
        use crate::model::RoomSnapshot;
        let view = MedalState {
            medals: vec![
                Medal {
                    anchor: 9,
                    room: 0,
                    ..Default::default()
                },
                Medal {
                    anchor: 99,
                    room: 42,
                    ..Default::default()
                },
                Medal {
                    anchor: 3,
                    cached_room: Some(88),
                    ..Default::default()
                },
                Medal {
                    anchor: 4,
                    room: 7,
                    ..Default::default()
                },
                Medal {
                    anchor: 5,
                    room: 55,
                    ..Default::default()
                },
            ],
            selected: [9, 99].into(),
            ..Default::default()
        };
        let mut snapshots = [
            RoomSnapshot {
                source: 7,
                id: 42,
                anchor: 9,
                ..Default::default()
            },
            RoomSnapshot {
                source: 8,
                id: 88,
                ..Default::default()
            },
            RoomSnapshot {
                source: 55,
                id: 55,
                anchor: 5,
                ..Default::default()
            },
        ];
        let mut rooms = MonitoredRooms::default();
        assert!(rooms.sync_identities(&[0, 7, 8], &snapshots));
        rooms.rebuild(&view.medals);
        snapshots[0].title = "新标题".into();
        assert!(!rooms.sync_identities(&[0, 7, 8], &snapshots));
        let mut search = SearchCache::default();
        assert_eq!(
            *search.filtered(&view, Filter::All, 1, "", Added, &rooms),
            [0, 2]
        );
        assert_eq!(
            *search.filtered(&view, Filter::All, 1, "", Missing, &rooms),
            [1, 3, 4]
        );
        assert_eq!(
            *search.filtered(&view, Filter::Selected, 1, "9", Added, &rooms),
            [0]
        );
        assert_eq!(
            *search.filtered(&view, Filter::Selected, 1, "9", Missing, &rooms),
            [1]
        );
        assert_eq!(
            *search.filtered(&view, Filter::All, 1, "UID:9", All, &rooms),
            [0]
        );
        assert_eq!(view.selected, [9, 99].into());
        assert!(rooms.sync_identities(&[42], &snapshots));
        rooms.rebuild(&view.medals);
        assert!(rooms.contains(&view.medals[1]));
        assert!(!rooms.contains(&view.medals[0]));
        let duplicates = [
            view.medals[1].clone(),
            Medal {
                anchor: 10,
                cached_room: Some(42),
                ..Default::default()
            },
        ];
        rooms.count_links(&duplicates);
        assert!(duplicates.iter().all(|medal| !rooms.contains(medal)));
        assert!(super::linked_row(&duplicates, 0, 42).is_none());
    }

    #[test]
    fn linked_row_never_falls_back_from_a_known_host_to_a_different_host() {
        use super::{linked_row, Medal};
        let rows = [
            Medal {
                anchor: 9,
                room: 42,
                ..Default::default()
            },
            Medal {
                anchor: 8,
                cached_room: Some(44),
                ..Default::default()
            },
        ];
        assert_eq!(linked_row(&rows, 9, 7), Some(&rows[0]));
        assert_eq!(linked_row(&rows, 0, 44), Some(&rows[1]));
        assert!(linked_row(&rows, 10, 42).is_none());
        assert!(linked_row(&rows, 0, 0).is_none());
    }

    #[test]
    fn progress_and_redraws_reuse_wall_and_search_results() {
        // 500 行首次复制后，100 次进度发布只同步轻量字段；查询缓存必须保留同一 Rc 且不再索引整墙。
        use super::{sync_snapshot, Filter, Medal, Rc, SearchCache, SharedMedals, SnapshotUpdate};
        let shared = SharedMedals::default();
        shared.lock().unwrap().medals = (1..=500)
            .map(|anchor| Medal {
                anchor,
                room: 1000 + anchor,
                name: format!("主播{anchor}"),
                medal_name: "Fans".into(),
                ..Default::default()
            })
            .collect();
        let mut view = MedalState::default();
        let mut search = SearchCache::default();
        medal::MEDAL_CLONES.set(0);
        assert_eq!(
            sync_snapshot(&shared, &mut view, false, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: true
            }
        );
        assert_eq!(medal::MEDAL_CLONES.replace(0), 500);
        let initial = search.visible(&view, Filter::All, 42, "无匹配");
        assert!(initial.is_empty());
        assert_eq!(search.indexed_rows, 500);
        for _ in 0..20 {
            assert!(Rc::ptr_eq(
                &initial,
                &search.visible(&view, Filter::All, 42, "无匹配")
            ));
        }
        for n in 1..=100 {
            {
                let mut state = shared.lock().unwrap();
                state.status = format!("当前进度 {n}");
                state.stats.done = n;
                state.running = n < 100;
                state.paused = n == 50;
                state.revision += 1;
            }
            assert_eq!(
                sync_snapshot(&shared, &mut view, true, &mut search),
                SnapshotUpdate::Progress
            );
            assert_eq!(view.status, format!("当前进度 {n}"));
            assert_eq!(
                (view.stats.done, view.running, view.paused, view.revision),
                (n, n < 100, n == 50, n as u64)
            );
            assert!(Rc::ptr_eq(
                &initial,
                &search.visible(&view, Filter::All, 42, "无匹配")
            ));
        }
        assert_eq!(medal::MEDAL_CLONES.get(), 0);
        assert_eq!(search.indexed_rows, 500);
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Unchanged
        );
    }

    #[test]
    fn incremental_wall_sync_clones_only_changed_rows_and_keeps_unchanged_storage() {
        use super::{sync_snapshot, Filter, Medal, SearchCache, SharedMedals, SnapshotUpdate};
        let shared = SharedMedals::default();
        let day = 42;
        let mut initial = MedalState {
            uid: 7,
            refreshed_at: 1000,
            selected: [100].into(),
            auto_like: true,
            sync_details: false,
            medals: (0..128)
                .map(|i| Medal {
                    anchor: 100 + i as u64,
                    room: 1000 + i as u64,
                    name: format!("主播{i}"),
                    medal_name: "勋章".into(),
                    avatar_url: format!("https://i0.hdslb.com/{i}.png"),
                    note: format!("备注{i}"),
                    live: Some(1),
                    live_at: Some(std::time::Instant::now()),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        initial.rows_changed();
        *shared.lock().unwrap() = initial;
        let mut view = MedalState::default();
        let mut search = SearchCache::default();
        medal::MEDAL_CLONES.set(0);
        assert_eq!(
            sync_snapshot(&shared, &mut view, false, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: true
            }
        );
        assert_eq!(
            medal::MEDAL_CLONES.get(),
            128,
            "首次恢复/重置允许完整复制一次墙"
        );
        assert_eq!(search.visible(&view, Filter::All, day, "主播").len(), 128);
        let first_name = view.medals[0].name.as_ptr();
        let last_note = view.medals[127].note.as_ptr();
        let first_addr = &view.medals[0] as *const Medal as usize;

        // 单行更新：只克隆被替换的那一行，未变行的对象地址和字符串缓冲区都保持原位。
        medal::MEDAL_CLONES.set(0);
        {
            let mut state = shared.lock().unwrap();
            state.medals[64].note.push_str(" · 新进度");
            state.rows_changed();
        }
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: false
            }
        );
        assert_eq!(
            medal::MEDAL_CLONES.get(),
            1,
            "128 行墙只改一行时只应克隆一行"
        );
        assert_eq!(view.medals[64].note, "备注64 · 新进度");
        assert_eq!(
            view.medals[0].name.as_ptr(),
            first_name,
            "未变行的字符串分配不能重建"
        );
        assert_eq!(view.medals[127].note.as_ptr(), last_note);
        assert_eq!(
            &view.medals[0] as *const Medal as usize, first_addr,
            "未变行仍在原 Vec 槽位"
        );

        // COR-01 保存选项也会调用 rows_changed；没有行内容变化时不克隆任何 Medal，但字段与持久化修订要同步。
        medal::MEDAL_CLONES.set(0);
        let durable = {
            let mut state = shared.lock().unwrap();
            state.auto_like = false;
            state.sync_details = true;
            state.rows_changed();
            state.durable_revision
        };
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: false
            }
        );
        assert_eq!(medal::MEDAL_CLONES.get(), 0);
        assert!(!view.auto_like && view.sync_details);
        assert_eq!(view.durable_revision, durable);
        assert_eq!(view.medals[0].name.as_ptr(), first_name);

        // 单行头像失效：只复制该行并通知界面丢弃旧头像来源，其余行不动。
        medal::MEDAL_CLONES.set(0);
        {
            let mut state = shared.lock().unwrap();
            state.medals[3].avatar_url.push_str("?v=2");
            state.rows_changed();
        }
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: true
            }
        );
        assert_eq!(medal::MEDAL_CLONES.get(), 1);
        assert!(view.medals[3].avatar_url.ends_with("?v=2"));
        assert_eq!(view.medals[0].name.as_ptr(), first_name);
        assert_eq!(view.medals[127].note.as_ptr(), last_note);

        // 名称参与搜索索引：只改一行也必须使索引失效并可重新查到它。
        medal::MEDAL_CLONES.set(0);
        {
            let mut state = shared.lock().unwrap();
            state.medals[0].name = "改名主播".into();
            state.rows_changed();
        }
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: false
            }
        );
        assert_eq!(medal::MEDAL_CLONES.get(), 1);
        assert!(search.fields.is_empty());
        assert_eq!(*search.visible(&view, Filter::All, day, "改名主播"), [0]);

        // 整墙刷新换掉全部主播仍完整复制新墙并失效搜索/头像缓存。
        medal::MEDAL_CLONES.set(0);
        {
            let mut state = shared.lock().unwrap();
            state.medals = (0..128)
                .map(|i| Medal {
                    anchor: 1000 + i as u64,
                    room: 2000 + i as u64,
                    name: format!("新主播{i}"),
                    medal_name: "新勋章".into(),
                    avatar_url: format!("https://i0.hdslb.com/new-{i}.png"),
                    note: format!("新备注{i}"),
                    ..Default::default()
                })
                .collect();
            state.rows_changed();
        }
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: true
            }
        );
        assert_eq!(medal::MEDAL_CLONES.get(), 128);
        assert_eq!(view.medals[0].anchor, 1000);
        assert_eq!(view.medals[127].anchor, 1127);
        assert!(search.fields.is_empty());

        // 账号切换走完整重置路径，旧墙与旧索引不能残留。
        medal::MEDAL_CLONES.set(0);
        {
            let mut state = shared.lock().unwrap();
            state.uid = 8;
            state.rows_changed();
        }
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: true
            }
        );
        assert_eq!(medal::MEDAL_CLONES.get(), 128);
        assert_eq!(view.uid, 8);
        assert!(search
            .visible(&view, Filter::All, day, "改名主播")
            .is_empty());
    }

    #[test]
    fn wall_search_tracks_selection_day_and_coalesced_row_changes() {
        // 把勾选、日期、搜索字段和头像变化分别推进，验证合并通知后缓存仍按正确维度失效且不跨字段匹配。
        use super::{sync_snapshot, Filter, Medal, SearchCache, SharedMedals, SnapshotUpdate};
        let shared = SharedMedals::default();
        let mut view = MedalState::default();
        let mut search = SearchCache::default();
        *shared.lock().unwrap() = MedalState {
            uid: 7,
            selected: [123].into(),
            medals: vec![
                Medal {
                    anchor: 123,
                    name: "ÄBC".into(),
                    medal_name: "Fans".into(),
                    feed_day: 42,
                    ..Default::default()
                },
                Medal {
                    anchor: 456,
                    room: 899,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        sync_snapshot(&shared, &mut view, false, &mut search);
        assert_eq!(*search.visible(&view, Filter::Selected, 42, ""), [0]);
        assert!(search.fields.is_empty());
        view.selected = [456].into();
        view.revision += 1;
        assert_eq!(*search.visible(&view, Filter::Selected, 42, ""), [1]);
        assert_eq!(*search.visible(&view, Filter::NoFeed, 42, ""), [1]);
        assert_eq!(*search.visible(&view, Filter::NoFeed, 43, ""), [0, 1]);
        for (query, index) in [(" äB ", 0), ("FANS", 0), ("123", 0), ("899", 1)] {
            assert_eq!(*search.visible(&view, Filter::All, 42, query), [index]);
        }
        for query in ["cfans", "0", "789"] {
            assert!(search.visible(&view, Filter::All, 42, query).is_empty());
        }
        assert_eq!(search.indexed_rows, 2);
        {
            let mut state = shared.lock().unwrap();
            state.medals[0].cached_room = Some(789);
            state.rows_changed();
            state.status = "新的提示".into();
            state.revision += 1;
        }
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: false
            }
        );
        assert_eq!(view.status, "新的提示");
        assert_eq!(*search.visible(&view, Filter::All, 42, "789"), [0]);
        {
            let mut state = shared.lock().unwrap();
            state.medals[0].avatar_url = "新头像".into();
            state.medals[0].live = Some(1);
            state.rows_changed();
        }
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: true
            }
        );
        assert_eq!(*search.visible(&view, Filter::Live, 42, "789"), [0]);
        assert_eq!(search.indexed_rows, 2);
        {
            let mut state = shared.lock().unwrap();
            state.uid = 8; // 账号切换，即便长度与版本相同，也要丢弃旧索引。
            state.medals[0].cached_room = None;
        }
        assert_eq!(
            sync_snapshot(&shared, &mut view, true, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: true
            }
        );
        assert!(search.visible(&view, Filter::Live, 42, "789").is_empty());
        assert_eq!(
            sync_snapshot(&shared, &mut view, false, &mut search),
            SnapshotUpdate::Wall {
                avatars_changed: true
            }
        );
        assert!(search.fields.is_empty());
    }

    #[test]
    fn entry_refresh_reuses_fresh_empty_walls_and_throttles_retries() {
        // 分别卡住 30 秒重复进入和 300 秒墙过期的边界。即使只差两秒，跨过北京时间零点也必须重新判断。
        let mut state = MedalState::default();
        assert!(auto_refresh_due(&state, None, 1000));
        assert!(!auto_refresh_due(&state, Some(1000), 1029));
        assert!(auto_refresh_due(&state, Some(1000), 1030));
        state.cached_at = Some(1000);
        assert!(auto_refresh_due(&state, None, 1001));
        state.cached_at = None;
        state.refreshed_at = 1000;
        assert!(!auto_refresh_due(&state, Some(999), 1299));
        assert!(auto_refresh_due(&state, Some(999), 1300));
        assert!(auto_refresh_due(&state, Some(999), 900));
        state.refreshed_at = 57599;
        assert!(auto_refresh_due(&state, Some(57598), 57600));
    }

    #[test]
    fn opted_in_entry_requires_saved_hosts_and_respects_the_repeat_guard() {
        // 开关本身不构成自动点赞名单；从未保存、明确空名单都要拒绝，非空名单仍遵守 30 秒入口间隔。
        let mut state = MedalState {
            refreshed_at: 1000,
            auto_like: true,
            ..Default::default()
        };
        assert!(!auto_refresh_due(&state, None, 1030));
        state.saved_selection = Some(Default::default());
        assert!(!auto_refresh_due(&state, None, 1030));
        state.saved_selection = Some(std::sync::Arc::new([7].into()));
        assert!(!auto_refresh_due(&state, Some(1000), 1029));
        assert!(auto_refresh_due(&state, Some(1000), 1030));
    }

    #[test]
    fn entry_skips_only_when_all_saved_hosts_finished_likes_today() {
        // 草稿与保存名单刻意错开。只要保存名单中有一人的完成日期、进度或任务缺失，就不能跳过整轮判断。
        let now = 150_000;
        let day = medal::beijing_day(now);
        let mut state = MedalState {
            refreshed_at: now,
            auto_like: true,
            saved_selection: Some(std::sync::Arc::new([7, 8].into())),
            selected: [9].into(),
            medals: [7, 8, 9]
                .map(|anchor| medal::Medal {
                    anchor,
                    task_day: day,
                    tasks: medal::Tasks {
                        like: Some(medal::Progress {
                            current: 1,
                            target: 1,
                            done: true,
                        }),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };
        assert!(!auto_refresh_due(&state, Some(now), now + 30));
        assert!(state.auto_like_enabled());
        assert!(auto_refresh_due(&state, None, now + 300)); // 正常刷新仍到期
        assert!(state.auto_like_due(day + 1));

        state.medals[1].task_day = day - 1;
        assert!(auto_refresh_due(&state, None, now));
        state.medals[1].task_day = day;
        state.medals[1].tasks.like = Some(medal::Progress {
            current: 0,
            target: 1,
            done: false,
        });
        assert!(auto_refresh_due(&state, None, now));
        state.medals[1].tasks.like = None;
        assert!(auto_refresh_due(&state, None, now));
    }

    #[test]
    fn empty_messages_separate_fetching_failure_empty_wall_and_filters() {
        // 有效空墙、缓存空墙、加载中和筛选无结果需要不同提示，避免把读取失败误报为账号没有勋章。
        let mut state = MedalState::default();
        assert!(empty_message(&state).contains("重试"));
        state.running = true;
        assert!(empty_message(&state).contains("正在获取"));
        state.running = false;
        state.cached_at = Some(0);
        assert!(empty_message(&state).contains("本地"));
        assert_eq!(cache_label(0, 100), "本地缓存");
        assert!(cache_label(10, 130).contains("2 分钟前"));
        state.cached_at = None;
        state.refreshed_at = 1;
        assert_eq!(empty_message(&state), "当前账号暂无勋章");
        assert!(empty_message(&medal::preview_state()).contains("筛选"));
    }

    #[test]
    fn stored_bar_only_appears_for_positive_values_and_keeps_the_raw_count() {
        // 未知与零值不画储存条，超过固定刻度仍保留真实文字，仅截断视觉宽度。
        assert_eq!(stored_progress(None), None);
        assert_eq!(stored_progress(Some(0)), None);
        assert_eq!(stored_progress(Some(5)), Some(("5/100".into(), 0.05)));
        assert_eq!(stored_progress(Some(125)), Some(("125/100".into(), 1.)));
    }

    #[test]
    fn task_bar_keeps_counts_and_respects_the_completion_flag() {
        // 完成标记可先于计数更新；条形画满但分子分母仍保留服务端原值，零分母不能产生无效比例。
        let task = |current, target, done| {
            task_display(&medal::Progress {
                current,
                target,
                done,
            })
        };
        assert_eq!(task(0, 10, false), ("0/10".into(), 0.));
        assert_eq!(task(4, 10, false), ("4/10".into(), 0.4));
        assert_eq!(task(10, 10, true), ("10/10 · 已完成".into(), 1.));
        assert_eq!(task(2, 10, true), ("2/10 · 已完成".into(), 1.));
        assert_eq!(progress_ratio(1, 0), 0.);
    }

    #[test]
    fn auto_danmaku_validates_and_publishes_only_saved_settings() {
        use super::{publish_saved, CacheChange, SharedMedals};
        let state = SharedMedals::default();
        let mut snapshot = state.lock().unwrap().clone();
        assert_eq!(snapshot.auto_danmaku_offline_seconds, 3600);
        let change = CacheChange::Danmaku {
            enabled: true,
            offline_seconds: 900,
        };
        snapshot.last_message = "晚上好".into();
        assert!(change
            .save(snapshot.clone(), |_| panic!("未保存名单不能开启"))
            .is_err());
        snapshot.saved_selection = Some(std::sync::Arc::new([7].into()));
        *state.lock().unwrap() = snapshot.clone();
        snapshot.last_message = "  ".into();
        assert!(change
            .save(snapshot.clone(), |_| panic!("空弹幕不能开启"))
            .is_err());
        snapshot.last_message = "早上好".into();
        let failed = change.save(snapshot.clone(), |_| anyhow::bail!("写入失败"));
        assert!(publish_saved(&state, change, failed).is_err());
        assert_eq!(state.lock().unwrap().last_message, "晚上好");
        let saved = change.save(snapshot, |_| Ok(()));
        publish_saved(&state, change, saved).unwrap();
        let mut next = state.lock().unwrap().clone();
        assert!(next.auto_danmaku_enabled);
        assert_eq!(next.auto_danmaku_offline_seconds, 900);
        assert_eq!(next.last_message, "早上好");
        next.saved_selection = None;
        next.last_message.clear();
        let disable = CacheChange::DisableDanmaku;
        publish_saved(&state, disable, disable.save(next, |_| Ok(()))).unwrap();
        let current = state.lock().unwrap();
        assert!(!current.auto_danmaku_enabled);
        assert_eq!(current.last_message, "早上好");
    }

    #[test]
    fn failed_clear_keeps_observations_for_the_next_save() {
        use super::{publish_saved, CacheChange, SharedMedals};
        let state = SharedMedals::default();
        let mut snapshot = medal::preview_state();
        snapshot.medals[0].free = Some(42);
        snapshot.medals[0].note = "已核对".into();
        *state.lock().unwrap() = snapshot.clone();
        // 写入回调中模拟磁盘已满，同时用非阻塞加锁验证共享状态仍可读取，后续保存选择也不能夹带失败的清除操作。
        let failed = CacheChange::ClearObservations.save(snapshot, |candidate| {
            assert!(candidate.medals[0].free.is_none());
            assert_eq!(state.try_lock().unwrap().medals[0].free, Some(42));
            anyhow::bail!("磁盘已满")
        });
        assert!(publish_saved(&state, CacheChange::ClearObservations, failed).is_err());
        let next = state.lock().unwrap().clone();
        let saved = CacheChange::Selection.save(next, |candidate| {
            assert_eq!(candidate.medals[0].note, "已核对");
            assert_eq!(candidate.medals[0].free, Some(42));
            Ok(())
        });
        publish_saved(&state, CacheChange::Selection, saved).unwrap();
        let next = state.lock().unwrap().clone();
        publish_saved(
            &state,
            CacheChange::ClearObservations,
            CacheChange::ClearObservations.save(next, |_| Ok(())),
        )
        .unwrap();
        assert!(state.lock().unwrap().medals[0].free.is_none());
    }

    #[test]
    fn stale_saves_cannot_replace_a_different_account_or_revision() {
        // 分别制造账号不同和持久化基线不同，两种迟到结果都不能把旧设置套入当前内存。
        let state = super::SharedMedals::default();
        for (uid, durable_revision) in [(1, 0), (0, 1)] {
            let stale = MedalState {
                uid,
                durable_revision,
                sync_details: true,
                ..Default::default()
            };
            let change = super::CacheChange::Options {
                auto_like: false,
                sync_details: true,
            };
            let error = super::publish_saved(&state, change, Ok(stale)).unwrap_err();
            assert!(error.is::<super::SavedNotApplied>());
            assert!(!state.lock().unwrap().sync_details);
        }
    }

    // 真实数据库保存用例使用进程号和原子序号隔离目录，析构只回收该用例独享的临时数据。
    struct SaveTestDir(std::path::PathBuf);
    impl SaveTestDir {
        fn new(label: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "bili-medal-save-{}-{label}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for SaveTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn save_racing_fixture() -> (super::SharedMedals, crate::api::Api, std::time::Instant) {
        // 先制造比墙更新的在线观测，尚不合并；后续保存回调精确安排它在快照写盘期间进入共享状态。
        use super::SharedMedals;
        use crate::api::Api;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};
        let now = crate::model::now();
        let day = medal::beijing_day(now);
        let old = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        let mut state = MedalState {
            uid: 7,
            account: "tester".into(),
            refreshed_at: now,
            selected: [11, 12].into_iter().collect(),
            saved_selection: Some(Arc::new([11].into_iter().collect())),
            auto_like: true,
            sync_details: false,
            medals: vec![
                medal::Medal {
                    anchor: 11,
                    room: 101,
                    name: "甲".into(),
                    live: Some(0),
                    live_at: Some(old),
                    tasks: medal::Tasks {
                        like: Some(medal::Progress {
                            current: 1,
                            target: 2,
                            done: false,
                        }),
                        ..Default::default()
                    },
                    detail_verified: true,
                    free: Some(42),
                    free_day: day,
                    feed_day: day,
                    today_feed: 7,
                    task_day: day,
                    note: "已核对".into(),
                    ..Default::default()
                },
                medal::Medal {
                    anchor: 12,
                    room: 102,
                    name: "乙".into(),
                    live: Some(0),
                    live_at: Some(old),
                    detail_verified: true,
                    free: Some(9),
                    free_day: day,
                    today_feed: 3,
                    task_day: day,
                    note: "稍后核对".into(),
                    ..Default::default()
                },
            ],
            status: "旧状态".into(),
            running: false,
            paused: false,
            ..Default::default()
        };
        state.rows_changed();
        let shared: SharedMedals = Arc::new(Mutex::new(state));
        let api = Api::new("bili_jct=fixture".into(), Default::default()).unwrap();
        let observed_at = Instant::now();
        api.record_room(101, 11, 1, observed_at);
        assert_eq!(api.recent_room(11, 101).unwrap().at, observed_at);
        (shared, api, observed_at)
    }

    // 在写盘回调返回前真实推进工作台观测，复现保存中途 merge_monitor 的时序。
    fn save_with_live_merge(
        change: super::CacheChange,
    ) -> (
        SaveTestDir,
        MedalState,
        serde_json::Value,
        std::time::Instant,
    ) {
        let dir = SaveTestDir::new("live-merge");
        let (state, api, observed_at) = save_racing_fixture();
        let snapshot = state.lock().unwrap().clone();
        let (old_revision, durable_revision) = (snapshot.revision, snapshot.durable_revision);
        let result = change.save(snapshot, |candidate| {
            {
                let mut current = state.lock().unwrap();
                current.merge_monitor(&api);
                assert_eq!(current.medals[0].live, Some(1));
                assert_eq!(current.medals[0].live_at, Some(observed_at));
                assert_eq!(current.medals[1].live, Some(0));
                assert!(current.revision > old_revision);
                assert_eq!(
                    current.durable_revision, durable_revision,
                    "实时观测合并不得推进持久化修订"
                );
            }
            medal::save_cache_to(candidate, dir.path())
        });
        let raw = crate::database::medal(dir.path(), 7)
            .unwrap()
            .expect("写盘返回 Ok 时数据库必须已有缓存");
        let disk: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        let success = super::publish_saved(&state, change, result)
            .expect("实时观测更新期间完成的保存仍应成功套用");
        assert_eq!(success, change.success());
        let current = state.lock().unwrap().clone();
        assert_eq!(
            current.medals[0].live,
            Some(1),
            "已保存的新快照不能覆盖保存期间到达的 live"
        );
        assert_eq!(
            current.medals[0].live_at,
            Some(observed_at),
            "实时观测时间戳必须保留"
        );
        assert_eq!(current.medals[1].live, Some(0));
        assert_eq!(current.durable_revision, durable_revision + 1);
        (dir, current, disk, observed_at)
    }

    #[test]
    fn options_saved_during_live_merge_apply_to_memory_and_disk() {
        use super::CacheChange;
        let change = CacheChange::Options {
            auto_like: false,
            sync_details: true,
        };
        let (_dir, current, disk, _) = save_with_live_merge(change);
        assert_eq!(
            change.success(),
            "已保存当前账号的勋章墙设置，下次进入或刷新时生效"
        );
        assert!(!current.auto_like && current.sync_details);
        assert_eq!(disk["auto_like"].as_bool(), Some(false));
        assert_eq!(disk["sync_details"].as_bool(), Some(true));
        // 磁盘保留的是整墙快照；同一份可持久化观测与内存一致，只有被明确视为临时的 live 不同。
        assert_eq!(disk["medals"][0]["live"], 0);
        assert_eq!(disk["medals"][0]["free"].as_u64(), current.medals[0].free);
        assert_eq!(
            disk["medals"][0]["today_feed"].as_u64(),
            Some(current.medals[0].today_feed)
        );
        assert_eq!(
            disk["medals"][1]["note"].as_str(),
            Some(current.medals[1].note.as_str())
        );
    }

    #[test]
    fn selection_saved_during_live_merge_applies_saved_set_and_auto_like() {
        use super::CacheChange;
        let (_dir, current, disk, _) = save_with_live_merge(CacheChange::Selection);
        assert_eq!(CacheChange::Selection.success(), "已保存该账号的主播选择");
        assert_eq!(
            current
                .saved_selection
                .as_deref()
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            [11, 12]
        );
        assert!(current.auto_like && current.auto_like_enabled());
        assert_eq!(disk["selected"], serde_json::json!([11, 12]));
        assert_eq!(disk["selection_saved"].as_bool(), Some(true));
        assert_eq!(disk["auto_like"].as_bool(), Some(true));
        assert_eq!(disk["medals"][0]["free"].as_u64(), Some(42));
    }

    #[test]
    fn clearing_observations_during_live_merge_clears_both_and_keeps_live() {
        use super::CacheChange;
        let (_dir, current, disk, _) = save_with_live_merge(CacheChange::ClearObservations);
        assert!(CacheChange::ClearObservations
            .success()
            .starts_with("已清除本账号的本地观测"));
        assert!(current.auto_like && !current.sync_details);
        for row in &current.medals {
            assert_eq!(row.free, None);
            assert_eq!((row.free_day, row.feed_day, row.task_day), (0, 0, 0));
            assert!(row.note.is_empty());
        }
        for row in disk["medals"].as_array().unwrap() {
            assert!(row["free"].is_null());
            assert_eq!(
                (
                    row["free_day"].as_u64(),
                    row["feed_day"].as_u64(),
                    row["task_day"].as_u64()
                ),
                (Some(0), Some(0), Some(0))
            );
            assert_eq!(row["note"], "");
        }
        assert_eq!(disk["auto_like"].as_bool(), Some(true));
        assert_eq!(current.medals[0].live, Some(1));
        assert_eq!(
            current.medals[0].task_day, 0,
            "清除后的任务日不能被旧快照恢复"
        );
    }

    #[test]
    fn saved_but_not_applied_distinguishes_reload_and_account_switch() {
        use super::{CacheChange, SavedNotApplied};
        let dir = SaveTestDir::new("reloaded");
        let (state, _api, _) = save_racing_fixture();
        let change = CacheChange::Options {
            auto_like: false,
            sync_details: true,
        };
        let snapshot = state.lock().unwrap().clone();
        let saved = change.save(snapshot, |candidate| {
            {
                // 写盘期间同一账号的整墙被重新加载：持久化内容变化并推进 durable_revision。
                let mut current = state.lock().unwrap();
                current.medals = vec![medal::Medal {
                    anchor: 99,
                    room: 999,
                    name: "新墙".into(),
                    live: Some(1),
                    ..Default::default()
                }];
                current.selected = [99].into();
                current.saved_selection = Some(std::sync::Arc::new([99].into()));
                current.auto_like = true;
                current.sync_details = false;
                current.rows_changed();
            }
            medal::save_cache_to(candidate, dir.path())
        });
        // 磁盘提交已成功，不能把“未套用”伪装为没有落盘。
        let disk: serde_json::Value =
            serde_json::from_slice(&crate::database::medal(dir.path(), 7).unwrap().unwrap())
                .unwrap();
        assert_eq!(
            (disk["auto_like"].as_bool(), disk["sync_details"].as_bool()),
            (Some(false), Some(true))
        );
        let error = super::publish_saved(&state, change, saved).unwrap_err();
        assert!(error.is::<SavedNotApplied>());
        let notice = error.to_string();
        assert!(
            notice.contains("已保存到本机")
                && notice.contains("勋章墙已重新加载")
                && notice.contains("未套用到当前界面")
        );
        {
            let current = state.lock().unwrap();
            assert_eq!(current.medals.len(), 1);
            assert_eq!(current.medals[0].anchor, 99);
            assert!(
                current.auto_like && !current.sync_details,
                "重载后的新墙与新偏好不能被旧保存覆盖"
            );
        }
        // 账号切换同样不能静默套用旧账号的偏好。
        let snapshot = state.lock().unwrap().clone();
        let saved = change.save(snapshot, |_| Ok(()));
        {
            let mut current = state.lock().unwrap();
            current.uid = 8;
            current.rows_changed();
        }
        let error = super::publish_saved(&state, change, saved).unwrap_err();
        assert!(error.is::<SavedNotApplied>());
        assert!(
            error.to_string().contains("账号已切换") && error.to_string().contains("已保存到本机")
        );
        let current = state.lock().unwrap();
        assert_eq!(current.uid, 8);
        assert!(!current.sync_details);
    }

    #[test]
    fn monitored_title_requires_a_running_monitor_and_matching_live_room() {
        // 监控必须正在运行且房间号精确匹配，历史标题、来源短号和已下播房间都不能充当当前标题。
        use crate::model::{RoomSnapshot, View};
        let mut view = View {
            running: true,
            rooms: vec![RoomSnapshot {
                id: 42,
                source: 7,
                title: "  晚间直播  ".into(),
                live: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            super::monitored_title(&view, 42, 9).as_deref(),
            Some("晚间直播")
        );
        assert_eq!(super::monitored_title(&view, 7, 9), None);
        view.running = false;
        assert_eq!(super::monitored_title(&view, 42, 9), None);
        view.running = true;
        view.rooms[0].live = Some(0);
        assert_eq!(super::monitored_title(&view, 42, 9), None);
        view.rooms[0].live = Some(1);
        view.rooms[0].title = "  ".into();
        assert_eq!(super::monitored_title(&view, 42, 9), None);
    }

    #[test]
    fn room_hint_prefers_refreshed_title_then_local_live_snapshot() {
        // 标题缺省先显示占位，监控读数可补缺；墙中明确取得的标题优先，悬停路径无需另发网络请求。
        use super::{Medal, MedalPanel, Shared};
        let logs = Shared::default();
        let mut medal = Medal {
            anchor: 9,
            room: 42,
            live: Some(1),
            name: "星河".into(),
            ..Default::default()
        };
        let hint = |row: &Medal| MedalPanel::medal_room_hint(row, false, &logs);
        assert_eq!(hint(&medal), "暂无标题\n打开 星河 的直播间");
        {
            let mut view = logs.lock().unwrap();
            view.running = true;
            view.rooms.push(crate::model::RoomSnapshot {
                id: 42,
                live: Some(1),
                title: "监控标题".into(),
                ..Default::default()
            });
        }
        assert_eq!(hint(&medal), "监控标题\n打开 星河 的直播间");
        logs.lock().unwrap().rooms.push(crate::model::RoomSnapshot {
            id: 42,
            anchor: 10,
            live: Some(1),
            title: "另一位主播".into(),
            ..Default::default()
        });
        assert_eq!(hint(&medal), "暂无标题\n打开 星河 的直播间");
        logs.lock().unwrap().rooms[1].anchor = 9;
        logs.lock().unwrap().rooms[1].live = Some(0);
        assert_eq!(hint(&medal), "暂无标题\n打开 星河 的直播间");
        logs.lock().unwrap().rooms.pop();
        medal.room_title = "刷新标题".into();
        assert_eq!(hint(&medal), "刷新标题\n打开 星河 的直播间");
    }

    #[test]
    fn offline_link_room_hint_handles_first_click_and_cached_number() {
        // 离线主播仍可查询并跳转；历史号码只影响链接提示，预览模式始终给出不打开外部房间的说明。
        use super::{Medal, MedalPanel, Shared};
        let logs = Shared::default();
        let mut row = Medal {
            anchor: 9,
            name: "星河".into(),
            live: Some(0),
            ..Default::default()
        };
        assert_eq!(
            MedalPanel::medal_room_hint(&row, false, &logs),
            "点击查询房间号并打开直播间"
        );
        row.cached_room = Some(88);
        assert_eq!(
            MedalPanel::medal_room_hint(&row, false, &logs),
            "打开 星河 的直播间"
        );
        assert_eq!(
            MedalPanel::medal_room_hint(&row, true, &logs),
            "示例预览不打开外部直播间"
        );
    }

    #[test]
    fn medal_room_hint_respects_missing_rooms_and_preview() {
        // 分开覆盖无身份、已有房间、空白标题与预览文案，保留有效标题时也要明确预览行为。
        use super::{Medal, MedalPanel};
        let logs = super::Shared::default();
        let mut medal = Medal::default();
        assert_eq!(
            MedalPanel::medal_room_hint(&medal, false, &logs),
            "缺少房间号，无法打开直播间"
        );
        medal.room = 42;
        medal.name = "星河".into();
        medal.room_title = "  ".into();
        assert_eq!(
            MedalPanel::medal_room_hint(&medal, false, &logs),
            "打开 星河 的直播间"
        );
        medal.room_title = " 晚间直播 ".into();
        assert_eq!(
            MedalPanel::medal_room_hint(&medal, false, &logs),
            "晚间直播\n打开 星河 的直播间"
        );
        assert_eq!(
            MedalPanel::medal_room_hint(&medal, true, &logs),
            "晚间直播\n示例预览不打开外部直播间"
        );
    }
}
