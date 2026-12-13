//! 独立的 GPUI 勋章页，管理账号接口、选择草稿、任务句柄及头像展示资源。
//!
//! 父窗口负责导航和整体安全退出；页面隐藏仅释放展示副本和图片，不停止勋章业务任务。
use crate::{
    api::Api,
    medal::{self, Action, Filter, Medal, MedalRunner, MedalState, SharedMedals},
    medal_avatar::{self, AvatarCache},
    model::Shared,
    store,
    ui_layout::{self, Palette as Colors, ViewMode},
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
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc, Mutex},
};

#[path = "medal_selection.rs"]
mod medal_selection;

/// state 是任务共享的真实状态，view 是可释放的界面快照；输入实体跨隐藏保留。
pub struct MedalPanel {
    state: SharedMedals,
    view: MedalState,
    logs: Shared,
    // 抽奖监控从这里克隆账号 Api，以共享限速、风控冷却与签名缓存。
    api: Option<Api>,
    runner: Option<MedalRunner>,
    last_refresh_attempt: Option<u64>,
    room_hover: Option<RoomHover>,
    preview: bool,
    closing: bool,
    gap: u64,
    filter: Filter,
    selection: medal_selection::WallSelection,
    view_mode: ViewMode,
    search: Entity<InputState>,
    message: Entity<InputState>,
    scroll: crate::ui_scroll::LazyRows,
    avatars: Option<AvatarCache>,
    // 当前墙中的规范 URL 用于过滤迟到结果；路径与 GPUI 图片缓存只在可见时保留。
    avatar_sources: HashSet<String>,
    avatar_paths: HashMap<String, PathBuf>,
    preview_avatars: HashMap<u64, Arc<Image>>,
    layout: Option<(Pixels, Pixels)>,
    image_cache: Entity<RetainAllImageCache>,
    suspended: bool,
    // 即便 revision 恰好相同，恢复页面后也必须重新核对快照及图片。
    snapshot_valid: bool,
    message_uid: u64,
    avatar_retry: bool,
    avatar_start_failed: bool,
    _subscriptions: Vec<Subscription>,
}
pub struct ViewModeChanged(pub ViewMode);
impl EventEmitter<ViewModeChanged> for MedalPanel {}

// 只保留当前悬停目标。移开或离开页面后取消排队请求并丢弃迟到结果。
struct RoomHover {
    anchor: u64,
    since: std::time::Instant,
    stop: Arc<AtomicBool>,
    reply: Option<std::sync::mpsc::Receiver<String>>,
}
impl Drop for RoomHover {
    fn drop(&mut self) { self.stop.store(true, std::sync::atomic::Ordering::Relaxed); }
}

impl MedalPanel {
    #[cfg(test)]
    pub(crate) fn render_fixture(&mut self, mode: ViewMode, select: bool, cx: &mut Context<Self>) -> ListState {
        assert!(self.preview);
        if !select {
            let mut state = self.state.lock().unwrap();
            let sample = state.medals[0].clone();
            state.medals = (1..=500).map(|anchor| Medal { anchor, ..sample.clone() }).collect();
            state.selected.clear();
            self.view = state.clone();
            self.view_mode = mode;
            self.scroll.top();
            cx.notify();
        } else {
            self.set_selected(201, true, cx);
            assert!(self.view.selected.contains(&201));
        }
        self.scroll.state.clone()
    }

    pub fn new(
        logs: Shared,
        preview: bool,
        view_mode: ViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = if preview {
            medal::preview_state()
        } else {
            MedalState::default()
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索主播、勋章、房间号或 UID"));
        let message =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入任务弹幕，最多20字"));
        let subscription = cx.subscribe_in(&search, window, |panel, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                panel.scroll.top();
                panel.selection.cancel_drag();
                cx.notify();
            }
        });
        Self {
            state: Arc::new(Mutex::new(view)),
            view: MedalState::default(),
            logs,
            api: None,
            runner: None,
            last_refresh_attempt: None,
            room_hover: None,
            preview,
            closing: false,
            gap: 1500,
            filter: Filter::All,
            selection: Default::default(),
            view_mode,
            search,
            message,
            scroll: Default::default(),
            avatars: None,
            avatar_sources: HashSet::new(),
            avatar_paths: HashMap::new(),
            preview_avatars: HashMap::new(),
            layout: None,
            image_cache: RetainAllImageCache::new(cx),
            suspended: true,
            snapshot_valid: false,
            message_uid: 0,
            avatar_retry: false,
            avatar_start_failed: false,
            _subscriptions: vec![subscription],
        }
    }
    /// 延迟读取加密凭据；后续调用复用同一账号 Api，换账号必须先 reset。
    pub fn account_api(&mut self, gap: u64) -> Result<Api> {
        ensure!(!self.preview, "示例预览不连接账号或网络");
        self.set_request_gap_ms(gap);
        if self.api.is_none() {
            let cookie = store::load_cookie()?;
            ensure!(!cookie.is_empty(), "请先在“账号与数据”保存 Cookie");
            let api = Api::new(cookie, Arc::new(AtomicBool::new(false)))?;
            api.set_request_gap_ms(self.gap);
            self.api = Some(api);
        }
        Ok(self.api.as_ref().unwrap().clone())
    }
    pub fn set_request_gap_ms(&mut self, gap: u64) {
        self.gap = gap.clamp(1500, 10000);
        if let Some(api) = &self.api {
            api.set_request_gap_ms(self.gap);
        }
    }
    /// 只由导航进入触发。可见性轮询、恢复窗口、搜索或重绘均不发起请求。
    pub fn on_enter(&mut self, gap: u64, cx: &mut Context<Self>) {
        if self.preview || self.closing || self.busy() {
            return;
        }
        self.set_request_gap_ms(gap);
        let now = crate::model::now();
        let due = auto_refresh_due(&self.state.lock().unwrap(), self.last_refresh_attempt, now);
        if due {
            self.start(Action::Enter, cx);
        }
    }
    pub fn quick_like(&mut self, gap: u64, cx: &mut Context<Self>) {
        if self.preview || self.closing || self.busy() { return; }
        self.set_request_gap_ms(gap);
        self.start(Action::LikeSaved, cx);
    }
    fn hover_room(&mut self, anchor: u64, hovered: bool) {
        if !hovered {
            if self.room_hover.as_ref().is_some_and(|h| h.anchor == anchor) { self.room_hover = None; }
            return;
        }
        if self.preview || self.closing || self.suspended || self.busy() || self.view.refreshed_at == 0 { return; }
        if !self.view.medals.iter().any(|m| m.anchor == anchor && m.live == Some(1) && m.room > 0 && m.room_title.is_empty()) { return; }
        self.room_hover = Some(RoomHover { anchor, since: std::time::Instant::now(), stop: Default::default(), reply: None });
    }
    fn poll_room_title(&mut self, cx: &mut Context<Self>) {
        let Some(hover) = self.room_hover.as_mut() else { return; };
        let anchor = hover.anchor;
        if let Some(reply) = &hover.reply {
            let title = match reply.try_recv() {
                Ok(title) => title,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(_) => { self.room_hover = None; return; }
            };
            self.room_hover = None;
            for wall in [&mut self.view, &mut *self.state.lock().unwrap()] {
                if let Some(row) = wall.medals.iter_mut().find(|m| m.anchor == anchor) {
                    row.room_title.clone_from(&title);
                }
            }
            cx.notify();
            return;
        }
        if hover.since.elapsed() < std::time::Duration::from_millis(400) { return; }
        let Some(api) = self.api.clone().filter(|a| a.cooldown_seconds() == 0) else { self.room_hover = None; return; };
        let Some(room) = self.view.medals.iter().find(|m| m.anchor == anchor).map(|m| m.room) else { self.room_hover = None; return; };
        let stop = hover.stop.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        hover.reply = Some(rx);
        let _ = std::thread::Builder::new().name("medal-room-title".into()).spawn(move || {
            let Ok(api) = api.with_stop(stop) else { return; };
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return; };
            let result = rt.block_on(crate::medal::room_profile(&api, anchor));
            rt.shutdown_background();
            if let Ok(data) = result {
                if data.room == room {
                    let title = data.title;
                    let _ = tx.send(if title.is_empty() { "暂无标题".into() } else { title });
                }
            }
        });
    }
    /// 以工作句柄尚未回收为准，包含响应收尾及缓存保存阶段。
    pub fn busy(&self) -> bool {
        self.runner.is_some()
    }
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(runner) = &self.runner {
            runner.stop();
            self.view.status = "正在停止勋章任务，等待已发送请求的响应…".into();
            self.state.lock().unwrap().status = self.view.status.clone();
            cx.notify();
        }
    }
    pub fn shutdown(&mut self, cx: &mut Context<Self>) {
        if let Some(cache) = &mut self.avatars {
            cache.stop();
        }
        self.closing = true;
        self.room_hover = None;
        self.stop(cx);
        cx.notify();
    }
    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        ensure!(!self.busy(), "请先停止勋章任务并等待结束");
        self.suspend_ui(window, cx);
        self.api = None;
        self.last_refresh_attempt = None;
        self.view = MedalState::default();
        self.message_uid = 0;
        self.filter = Filter::All;
        self.selection = Default::default();
        self.scroll = Default::default();
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        *self.state.lock().unwrap() = self.view.clone();
        self.message
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
        Ok(())
    }
    /// 隐藏时取消头像下载并清理图片资源，保留后台任务、勾选、搜索及弹幕输入草稿。
    pub fn suspend_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.suspended {
            return;
        }
        self.suspended = true;
        self.selection.cancel_drag();
        self.room_hover = None;
        self.avatars.take(); // 析构会取消排队工作及在途 HTTP，磁盘头像缓存仍保留。
        self.avatar_sources = HashSet::new();
        self.avatar_paths = HashMap::new();
        self.image_cache
            .update(cx, |cache, cx| cache.clear(window, cx));
        for (_, image) in self.preview_avatars.drain() {
            ImageSource::from(image).remove_asset(cx);
        }
        self.preview_avatars = HashMap::new();
        self.view = MedalState::default();
        self.snapshot_valid = false;
        self.avatar_retry = false;
        self.avatar_start_failed = false;
        self.layout = None;
        self.scroll.suspend();
    }
    /// 隐藏时仍回收已完成的任务句柄；可见时才复制变化快照、启动头像及消费图片结果。
    pub fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>, visible: bool) {
        if self.runner.as_ref().is_some_and(MedalRunner::finished) {
            self.runner.take();
            if visible {
                cx.notify();
            }
        }
        if !visible {
            self.suspend_ui(window, cx);
            return;
        }
        self.suspended = false;
        self.poll_room_title(cx);
        let layout = (self.scroll.state.viewport_bounds().size.width, window.rem_size());
        if self.layout != Some(layout) {
            self.layout = Some(layout);
            cx.notify();
        }
        let next = {
            let state = self.state.lock().unwrap();
            (!self.snapshot_valid
                || state.revision != self.view.revision
                || state.uid != self.view.uid)
                .then(|| state.clone())
        };
        if let Some(next) = next {
            let avatars_changed = !self.snapshot_valid
                || next.medals.len() != self.view.medals.len()
                || next
                    .medals
                    .iter()
                    .zip(&self.view.medals)
                    .any(|(next, old)| next.avatar_url != old.avatar_url);
            // 同账号后台刷新不覆盖尚未发送的输入，只有账号改变时载入该账号上次消息。
            if next.uid != self.message_uid {
                self.message.update(cx, |input, cx| {
                    input.set_value(next.last_message.clone(), window, cx)
                });
                self.message_uid = next.uid;
            }
            self.view = next;
            self.snapshot_valid = true;
            if avatars_changed {
                self.reconcile_avatars(window, cx);
            }
            cx.notify();
        }
        if !self.closing {
            if !self.preview && !self.avatar_sources.is_empty()
                && self.avatars.is_none() && !self.avatar_start_failed {
                match AvatarCache::start() {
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
                // 队列满时下次只重绘当前视口，不追赶已经滚出屏幕的请求。
                if std::mem::take(&mut self.avatar_retry) {
                    cx.notify();
                }
                let loaded = cache.drain();
                self.accept_avatars(loaded, cx);
            }
        }
    }
    /// 墙数据变化时同步源集合，移除消失头像的界面缓存，不清理可跨启动复用的磁盘文件。
    fn reconcile_avatars(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.avatar_sources = self
            .view
            .medals
            .iter()
            .filter_map(|medal| medal_avatar::normalize_url(&medal.avatar_url))
            .collect();
        if let Some(cache) = &mut self.avatars {
            cache.retain_sources(&self.avatar_sources);
        }
        let mut removed = Vec::new();
        self.avatar_paths.retain(|source, path| {
            let keep = self.avatar_sources.contains(source);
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
            // 下载期间刷新可能已移除该 URL，迟到结果不能重新塞回当前墙的头像映射。
            if !loaded.source.is_empty() && !self.avatar_sources.contains(&loaded.source) {
                continue;
            }
            match loaded.result {
                Ok(path) => {
                    self.avatar_paths.insert(loaded.source, path);
                    changed = true;
                }
                Err(error) => self
                    .logs
                    .lock()
                    .unwrap()
                    .log(format!("勋章头像加载失败，将使用文字头像：{error}")),
            }
        }
        if changed { cx.notify(); }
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
        state.revision += 1;
        self.view.status = status;
        cx.notify();
    }
    fn start(&mut self, action: Action, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.closing, "程序正在退出，不能启动新的勋章任务");
            ensure!(!self.busy(), "已有勋章任务正在执行");
            let refresh = action.is_refresh();
            self.room_hover = None;
            if refresh || matches!(action, Action::LikeSaved | Action::Like) {
                self.last_refresh_attempt = Some(crate::model::now());
            }
            let api = self.account_api(self.gap)?;
            self.runner = Some(MedalRunner::start(
                api,
                self.state.clone(),
                self.logs.clone(),
                action,
            )?);
            if refresh {
                self.avatar_start_failed = false;
                if let Some(cache) = &mut self.avatars {
                    let loaded = cache.retry_failed();
                    self.accept_avatars(loaded, cx);
                }
            }
            // 即时显示进度，整面墙只由 tick 按版本同步，避免连续复制两次。
            self.view.status.clone_from(&self.state.lock().unwrap().status);
            self.view.running = true;
            self.view.paused = false;
            Ok(())
        })();
        if let Err(error) = result {
            self.feedback(Err(error), "", cx);
        } else {
            cx.notify();
        }
    }
    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(runner) = &self.runner {
            let paused = !self.view.paused;
            runner.pause(paused);
            let mut state = self.state.lock().unwrap();
            state.paused = paused;
            state.revision += 1;
            self.view = state.clone();
            self.snapshot_valid = false;
            cx.notify();
        }
    }
    fn set_selected(&mut self, anchor: u64, selected: bool, cx: &mut Context<Self>) {
        if self.busy() || self.closing || self.view.refreshed_at == 0 {
            return;
        }
        let mut state = self.state.lock().unwrap();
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
    fn visible_indices(&self, cx: &App, day: u64) -> Vec<usize> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.view
            .medals
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                self.filter.matches(row, &self.view.selected, day)
                    && (query.is_empty()
                        || row.name.to_lowercase().contains(&query)
                        || row.medal_name.to_lowercase().contains(&query)
                        || (row.room != 0 && row.room.to_string().contains(&query))
                        || row.anchor.to_string().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }
    /// “全选当前/取消当前”只作用于筛选及搜索后可见的主播，其他选择保持不变。
    fn select_visible(&mut self, selected: bool, cx: &mut Context<Self>) {
        if self.busy() || self.closing || self.view.refreshed_at == 0 {
            return;
        }
        let rows = self.visible_indices(cx, medal::beijing_day(crate::model::now()));
        let mut state = self.state.lock().unwrap();
        for index in rows {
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
        let result = (|| -> Result<()> {
            ensure!(!self.busy(), "请等待勋章任务结束后保存选择");
            let mut state = self.state.lock().unwrap();
            ensure!(state.refreshed_at > 0, "请等待勋章墙更新成功");
            let selected = Arc::new(state.selected.clone());
            let previous = state.saved_selection.replace(selected);
            let previous_auto = state.auto_like;
            state.auto_like = state.auto_like_enabled();
            if !self.preview {
                if let Err(error) = medal::save_cache(&state) {
                    state.saved_selection = previous;
                    state.auto_like = previous_auto;
                    return Err(error);
                }
            }
            Ok(())
        })();
        self.feedback(result, "已保存该账号的主播选择", cx);
    }
    fn set_options(&mut self, auto_like: bool, sync_details: bool, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.busy() && !self.preview && !self.closing, "请等待勋章任务结束");
            let mut state = self.state.lock().unwrap();
            ensure!(state.refreshed_at > 0 && state.uid == self.view.uid, "请先刷新勋章墙");
            ensure!(!auto_like || state.saved_selection.as_ref().is_some_and(|ids| !ids.is_empty()), "请先勾选主播并保存选择");
            let previous = (state.auto_like, state.sync_details);
            (state.auto_like, state.sync_details) = (auto_like, sync_details);
            if let Err(error) = medal::save_cache(&state) {
                (state.auto_like, state.sync_details) = previous;
                return Err(error);
            }
            (self.view.auto_like, self.view.sync_details) = (auto_like, sync_details);
            Ok(())
        })();
        self.feedback(result, "已保存当前账号的勋章墙设置，下次进入或刷新时生效", cx);
    }
    /// 只清除本地亲密度和任务有效日期，不向服务端重置任务或修改已获得亲密度。
    fn clear_observations(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.busy(), "请先停止勋章任务");
            let mut state = self.state.lock().unwrap();
            ensure!(state.refreshed_at > 0, "请等待勋章墙更新成功");
            for row in &mut state.medals {
                row.free = None;
                row.free_day = 0;
                row.feed_day = 0;
                row.task_day = 0;
                row.note.clear();
            }
            state.revision += 1;
            self.view = state.clone();
            if !self.preview {
                medal::save_cache(&state)?;
            }
            Ok(())
        })();
        self.feedback(result, "已清除本账号的本地观测。勾选主播后点「查询任务」可重新获取进度。", cx);
    }
}

/// 刷新失败或手动停止后限制快速切页重试。手动按钮直接走 start，不受此限制。
fn auto_refresh_due(state: &MedalState, attempted: Option<u64>, now: u64) -> bool {
    (state.needs_refresh(now) || state.auto_like_enabled()) && !attempted.is_some_and(|last| {
        medal::beijing_day(last) == medal::beijing_day(now)
            && now.checked_sub(last).is_some_and(|age| age < 30)
    })
}

fn empty_message(view: &MedalState) -> &'static str {
    if !view.medals.is_empty() {
        "没有符合筛选条件的主播"
    } else if view.running {
        if view.paused { "勋章墙加载已暂停" } else { "正在获取勋章墙…" }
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
    let value = value.into();
    let caller = std::panic::Location::caller();
    div()
        .id(SharedString::from(format!(
            "medal-label:{}:{}:{}",
            caller.file(),
            caller.line(),
            value
        )))
        .role(Role::Label)
        .aria_value(value.clone())
        .child(value)
}
fn chip(value: impl Into<SharedString>, color: Hsla, c: Colors) -> Div {
    div()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .bg(c.wash(color))
        .text_xs()
        .whitespace_nowrap()
        .text_color(color)
        .child(label(value))
}
/// 储存亲密度按原勋章墙的 100 刻度显示，超出刻度也保留实数。
const STORED_SCALE: u64 = 100;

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
                .child(div().flex_shrink_0().text_color(c.muted).child(label(name)))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color)
                        .child(label(value)),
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
    /// 优先离线预览图或本地下载图；源无效、未加载及渲染失败均回退到主播首字。
    fn medal_identity(&self, medal: &Medal, c: Colors, cx: &mut Context<Self>) -> Div {
        let selected = self.view.selected.contains(&medal.anchor);
        let locked = self.busy() || self.closing || self.view.refreshed_at == 0;
        let anchor = medal.anchor;
        let initial = medal.name.chars().next().unwrap_or('播').to_string();
        let source = self
            .preview_avatars
            .get(&anchor)
            .cloned()
            .map(ImageSource::from)
            .or_else(|| {
                medal_avatar::normalize_url(&medal.avatar_url)
                    .and_then(|source| self.avatar_paths.get(&source).cloned())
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
        let name = if medal.name.trim().is_empty() {
            format!("UID {anchor}")
        } else {
            medal.name.clone()
        };
        let anchor_name = div()
            .id(("medal-space", anchor))
            .min_w_0()
            .truncate()
            .font_weight(FontWeight::SEMIBOLD)
            .child(label(name.clone()))
            .when(anchor > 0 && !self.preview && !self.closing, |target| {
                Self::medal_link(
                    target,
                    format!("https://space.bilibili.com/{anchor}"),
                    format!("打开 {name} 的个人空间"),
                    c,
                )
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(format!(
                        "打开个人空间 · {name}（UID {anchor}）"
                    ))
                    .build(window, cx)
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
                Checkbox::new(("medal-select", anchor))
                    .large()
                    .checked(selected)
                    .flex_shrink_0()
                    .p_1p5()
                    .rounded_md()
                    .accessibility_label(format!("选择主播 · {}", medal.name))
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
            )
    }

    fn medal_progress(&self, medal: &Medal, day: u64, c: Colors) -> Div {
        let intimacy = progress_ratio(medal.intimacy, medal.next_intimacy);
        let feed = if medal.wall_day == day {
            medal.today_feed
        } else {
            0
        };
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
            .child(meter(
                if medal.got_feed_today(day) {
                    "今日已获取"
                } else {
                    "今日获取"
                },
                format!(
                    "{feed}/{}{}",
                    medal.day_limit,
                    if medal.wall_day == day {
                        ""
                    } else {
                        " · 待刷新"
                    }
                ),
                progress_ratio(feed, medal.day_limit),
                c.green,
                c,
            ))
            .when_some(stored_progress(medal.free), |column, (value, ratio)| {
                column.child(meter("储存亲密度", value, ratio, c.purple, c))
            })
    }

    fn medal_link(target: Stateful<Div>, url: String, action: String, c: Colors) -> Stateful<Div> {
        target
            .role(Role::Link)
            .aria_label(action)
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .hover(|style| style.text_color(c.accent).underline())
            .focus_visible(|style| style.text_color(c.accent).underline())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.open_url(&url);
            })
    }

    fn medal_room_hint(medal: &Medal, preview: bool) -> String {
        let action = if medal.room == 0 {
            "缺少房间号，无法打开直播间".into()
        } else if preview {
            "示例预览不打开外部直播间".into()
        } else {
            format!("打开直播间 {}", medal.room)
        };
        match medal.room_title.trim() {
            "" => action,
            title => format!("{title}\n{action}"),
        }
    }

    fn medal_status(&self, medal: &Medal, c: Colors, cx: &mut Context<Self>) -> Div {
        let anchor = medal.anchor;
        let room = medal.room;
        let panel = cx.weak_entity();
        let live = match medal.live {
            Some(1) => "直播中",
            Some(2) => "轮播",
            Some(0) => "未开播",
            _ => "状态待确认",
        };
        let live_color = if medal.live == Some(1) { c.green } else { c.muted };
        let status = chip(live, live_color, c)
            .id(("medal-room", anchor))
            .when(room > 0 && !self.preview && !self.closing, |target| {
                Self::medal_link(
                    target,
                    format!("https://live.bilibili.com/{room}"),
                    format!("{live}，打开直播间 {room}"),
                    c,
                )
            })
            .on_hover(cx.listener(move |panel, hovered: &bool, _, _| {
                panel.hover_room(anchor, *hovered)
            }))
            .tooltip(move |window, cx| {
                // 悬停后标题可能才返回。提示浮层每次重绘都读最新的同一主播和房间。
                let panel = panel.clone();
                gpui_kit::component::tooltip::Tooltip::element(move |window, cx| {
                    let hint = panel.upgrade().and_then(|panel| {
                        let panel = panel.read(cx);
                        panel
                            .view
                            .medals
                            .iter()
                            .find(|item| item.anchor == anchor && item.room == room)
                            .map(|item| Self::medal_room_hint(item, panel.preview))
                    });
                    div()
                        .max_w((cx.theme().font_size * 26.).min(window.viewport_size().width * 0.85))
                        .child(label(hint.unwrap_or_default()))
                })
                .build(window, cx)
            });
        row()
            .flex_wrap()
            .gap_1()
            .child(status)
            .child(chip(
                medal.light_label(),
                if medal.lit == Some(true) {
                    c.amber
                } else {
                    c.muted
                },
                c,
            ))
            .child(
                div()
                    .ml_auto()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(if room > 0 { c.muted } else { c.amber })
                    .child(label(if room > 0 {
                        format!("房间 {room}")
                    } else {
                        "缺少房间号".into()
                    })),
            )
    }

    /// 不把未查、跨日或接口没有返回的任务画成零进度。
    fn medal_tasks(&self, medal: &Medal, day: u64, c: Colors) -> Div {
        let tasks = &medal.tasks;
        let column = col().min_w_0().gap_1().text_xs().text_color(c.muted);
        if medal.task_day != day {
            return column.child(label("任务进度待获取"));
        }
        if tasks == &medal::Tasks::default() {
            return column.child(label("暂无可用任务"));
        }
        column.children(
            [
                ("点赞进度", &tasks.like, c.amber),
                ("观看进度", &tasks.watch, c.blue),
                ("弹幕进度", &tasks.danmaku, c.purple),
            ]
            .into_iter()
            .filter_map(|(name, task, color)| {
                let (value, ratio) = task_display(task.as_ref()?);
                Some(meter(name, value, ratio, color, c))
            }),
        )
    }

    fn medal_card(
        &self,
        medal: &Medal,
        day: u64,
        c: Colors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.view.selected.contains(&medal.anchor);
        col()
            .id(("medal", medal.anchor))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .p_3()
            .gap_2()
            .bg(c.panel)
            .rounded_xl()
            .border_1()
            .border_color(if selected { c.accent } else { c.line })
            .child(self.medal_identity(medal, c, cx))
            .child(self.medal_status(medal, c, cx))
            .child(self.medal_progress(medal, day, c))
            .child(
                self.medal_tasks(medal, day, c)
                    .mt_auto()
                    .pt_2()
                    .border_t_1()
                    .border_color(c.line),
            )
            .when(!medal.note.is_empty(), |card| {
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
        let progress = self.medal_progress(medal, day, c);
        let tasks = self.medal_tasks(medal, day, c);
        let content = if width >= 840. {
            row()
                .items_start()
                .gap_5()
                .child(summary.flex_1())
                .child(progress.w(relative(0.31)).flex_shrink_0())
                .child(tasks.w(relative(0.29)).flex_shrink_0())
        } else {
            col().gap_3().child(summary).child(
                div()
                    .grid()
                    .grid_cols(if width >= 490. { 2 } else { 1 })
                    .gap_3()
                    .child(progress)
                    .child(tasks),
            )
        };
        col()
            .id(("medal", medal.anchor))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .p_3()
            .gap_2()
            .bg(c.panel)
            .border_b_1()
            .border_color(c.line)
            .border_l_2()
            .when(selected, |row| row.border_color(c.accent))
            .child(content)
            .when(!medal.note.is_empty(), |row| {
                let color = if medal.note.contains("失败") {
                    c.danger
                } else {
                    c.muted
                };
                row.child(div().text_xs().text_color(color).child(label(medal.note.clone())))
            })
    }

    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode != mode {
            self.view_mode = mode;
            self.scroll.top();
            self.selection.cancel_drag();
            cx.emit(ViewModeChanged(mode));
            cx.notify();
        }
    }
    fn wall_header(&self, visible: &[usize], day: u64, c: Colors, cx: &mut Context<Self>) -> Div {
        let busy = self.busy();
        let disabled = busy || self.preview || self.closing;
        let locked = busy || self.closing || self.view.refreshed_at == 0;
        let tasks_disabled = locked || self.preview || self.view.selected.is_empty();
        let total = visible.len();
        let now = crate::model::now();
        let live = self.view.medals.iter().filter(|m| m.live == Some(1)).count();
        let no_feed = self.view.medals.iter().filter(|m| !m.got_feed_today(day)).count();
        let saved = self.view.saved_selection.as_ref().map_or(0, |ids| ids.len());
        let selected = self.view.selected.len();
        let visible_selected = visible.iter().filter(|&&i| self.view.selected.contains(&self.view.medals[i].anchor)).count();
        let hidden_selected = selected.saturating_sub(visible_selected);
        let status = match self.view.cached_at {
            Some(time) => format!("{} · {}", cache_label(time, now), self.view.status),
            None => self.view.status.clone(),
        };
        let mode = self.view_mode;
        col()
            .w_full()
            .pr_3()
            .pb_2()
            .flex_shrink_0()
            .text_color(c.ink)
            .gap_2()
            .child(
                col()
                    .flex_shrink_0()
                    .p_3()
                    .gap_2()
                    .bg(c.panel)
                    .border_1()
                    .border_color(c.line)
                    .rounded_xl()
                    .child(
                        row()
                            .flex_wrap()
                            .justify_between()
                            .child(
                                col()
                                    .gap_1()
                                    .child(row().flex_wrap().gap_2().child(div().font_weight(FontWeight::SEMIBOLD).child(label(
                                        if self.view.account.is_empty() {
                                            "当前账号勋章墙".into()
                                        } else {
                                            self.view.account.clone()
                                        },
                                    )))
                                    .child(chip(format!("已选 {selected}"), c.accent, c))
                                    .child(chip(format!("直播中 {live}"), c.green, c)))
                                    .child(div().text_xs().text_color(c.muted).child(label(
                                        format!("共 {} 枚勋章 · 今日未获取 {no_feed} · 已保存 {saved} 位", self.view.medals.len())))),
                            )
                            .child(
                                row()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        Button::new("medal-refresh")
                                            .small()
                                            .label("刷新勋章墙")
                                            .tooltip("更新勋章和直播状态，保留仍在墙上的主播勾选。\n要看每日进度，请点「查询任务」。")
                                            .disabled(disabled)
                                            .on_click(cx.listener(|panel, _, _, cx| {
                                                panel.start(Action::Refresh, cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("medal-progress")
                                            .small()
                                            .label("查询任务")
                                            .tooltip("读取所有已选主播的点赞、观看和弹幕进度。\n只查询，不会点赞或发弹幕。")
                                            .disabled(tasks_disabled)
                                            .on_click(cx.listener(|panel, _, _, cx| {
                                                panel.start(Action::Progress, cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("medal-like")
                                            .small()
                                            .primary()
                                            .label("点赞所选直播")
                                            .tooltip("为已勾选且正在直播的主播点赞，跳过已完成的任务。\n筛选隐藏的已选主播也在范围内。")
                                            .disabled(tasks_disabled)
                                            .on_click(cx.listener(|panel, _, _, cx| {
                                                panel.start(Action::Like, cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("medal-pause")
                                            .small()
                                            .label(if self.view.paused {
                                                "继续"
                                            } else {
                                                "暂停"
                                            })
                                            .tooltip(if self.view.paused {
                                                "接着执行本批任务，继续上次剩余的等待时间。"
                                            } else {
                                                "暂停本批勋章任务并保留进度。抽奖监控继续运行。"
                                            })
                                            .disabled(!busy || self.closing)
                                            .on_click(cx.listener(|panel, _, _, cx| {
                                                panel.toggle_pause(cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("medal-stop")
                                            .small()
                                            .label("停止")
                                            .tooltip("取消本批未发送的请求，等待已发送的请求返回。\n想稍后继续同一批，请点「暂停」。")
                                            .disabled(!busy)
                                            .on_click(
                                                cx.listener(|panel, _, _, cx| panel.stop(cx)),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div().flex_1().min_w(px(180.)).child(
                                    Input::new(&self.message)
                                        .small()
                                        .aria_label("任务弹幕内容")
                                        .disabled(disabled),
                                ),
                            )
                            .child(
                                Button::new("medal-send")
                                    .small()
                                    .label("发送未开播任务弹幕")
                                    .tooltip("向所有已选且未开播的主播发送上方弹幕。\n按任务缺口逐条发送，可能发送多次。主播开播后停止。")
                                    .disabled(tasks_disabled)
                                    .on_click(cx.listener(|panel, _, _, cx| {
                                        let message =
                                            panel.message.read(cx).value().trim().to_string();
                                        panel.start(Action::Danmaku(message), cx);
                                    })),
                            ),
                    )
                    .child(row().flex_wrap().gap_3().text_sm()
                        .child(Checkbox::new("medal-auto-like")
                            .label("进入时自动点赞已保存的直播主播")
                            .checked(self.view.auto_like_enabled())
                            .tooltip("仅使用本账号已保存的名单。开启后下次进入勋章墙时执行一轮，30 秒内重复进入不触发。")
                            .disabled(locked || self.preview || saved == 0)
                            .on_change(cx.listener(|panel, value: &bool, _, cx| panel.set_options(*value, panel.view.sync_details, cx))))
                        .child(Checkbox::new("medal-sync-details")
                            .label("刷新时同步明细")
                            .checked(self.view.sync_details)
                            .tooltip("只查询已勾选且上次储存亲密度大于 0 的主播。查询全部勾选请点「查询任务」。")
                            .disabled(locked || self.preview)
                            .on_change(cx.listener(|panel, value: &bool, _, cx| panel.set_options(panel.view.auto_like, *value, cx)))))
                    .when(!self.view.stats.write_kind.is_empty(), |card| {
                        card.child(div().text_xs().text_color(c.ink).child(label(self.view.stats.summary())))
                    })
                    .when(hidden_selected > 0, |d| d.child(label(format!("另有 {hidden_selected} 位已选主播未显示，执行任务时仍计入名单。"))
                        .text_sm().text_color(c.amber)))
                    .child(div().text_xs().text_color(if self.view.cached_at.is_some() {
                        c.amber
                    } else if !busy && self.view.refreshed_at == 0 {
                        c.danger
                    } else {
                        c.blue
                    }).child(label(if self.view.paused { format!("已暂停 · {status}") } else { status }))),
            )
            .child(col().flex_shrink_0().gap_2().p_3().rounded_xl().bg(c.panel).border_1().border_color(c.line)
            .child(
                row()
                    .flex_shrink_0()
                    .flex_wrap()
                    .gap_2()
                    .child(label("筛选").text_xs().text_color(c.muted))
                    .children(Filter::ALL.into_iter().map(|(filter, title)| {
                        Button::new(("medal-filter", filter as usize))
                            .small()
                            .compact()
                            .ghost()
                            .label(title)
                            .tooltip(match filter {
                                Filter::All => "取消分类限制，保留搜索词和勾选。",
                                Filter::Selected => "查看勾选的主播。清空搜索词可核对完整任务名单。",
                                Filter::Live => "显示上次更新时正在直播的主播。筛选不改变勾选。",
                                Filter::NoFeed => "今天还没查到亲密度增长的主播也会列在这里。\n任务已完成不代表已获得亲密度。",
                                Filter::Lit => "显示已点亮的勋章。点亮状态与今天是否获得亲密度分开统计。",
                            })
                            .toggled(self.filter == filter)
                            .bg(if self.filter == filter {
                                c.tint
                            } else {
                                c.panel
                            })
                            .text_color(if self.filter == filter {
                                c.accent
                            } else {
                                c.muted
                            })
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.filter = filter;
                                panel.scroll.top();
                                panel.selection.cancel_drag();
                                cx.notify();
                            }))
                    })).child(label(format!("显示 {total} / {}", self.view.medals.len())).ml_auto().text_xs().text_color(c.muted)),
            )
            .child(self.highlight_controls(c, locked, cx))
            .child(
                row()
                    .flex_shrink_0()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.))
                            .child(Input::new(&self.search).small().aria_label("搜索勋章墙").cleanable(true)
                                .prefix(Icon::new(IconName::Search).size_4())),
                    )
                    .child(
                        Button::new("medal-select-visible")
                            .small()
                            .compact()
                            .label("全选当前")
                            .tooltip("勾选符合当前分类和搜索条件的所有主播，包括屏幕下方的结果。\n保留其他勾选。")
                            .disabled(locked || total == 0)
                            .on_click(cx.listener(|p, _, _, cx| p.select_visible(true, cx))),
                    )
                    .child(
                        Button::new("medal-deselect-visible")
                            .small()
                            .compact()
                            .label("取消当前")
                            .tooltip("取消勾选当前分类和搜索结果中的所有主播。其他勾选保持不变。")
                            .disabled(locked || total == 0)
                            .on_click(cx.listener(|p, _, _, cx| p.select_visible(false, cx))),
                    )
                    .child(
                        Button::new("medal-save-selection")
                            .small()
                            .icon(IconName::Save)
                            .label("保存选择")
                            .tooltip("记住本账号的全部勾选，下次打开时恢复。\n保存空名单后，下次也不会自动勾选直播中的主播。")
                            .disabled(locked)
                            .on_click(cx.listener(|p, _, _, cx| p.save_selection(cx))),
                    )
                    .child(ui_layout::view_switch(
                        "medal-view-mode",
                        mode,
                        cx,
                        cx.listener(|panel, mode: &ViewMode, _, cx| panel.set_view_mode(*mode, cx)),
                    )),
            ))
            .when(visible.is_empty(), |container| {
                container.child(col().items_center().p_5().rounded_xl().bg(c.panel).text_color(c.muted)
                    .child(Icon::new(IconName::Gift).size_6().text_color(c.accent))
                    .child(label(empty_message(&self.view)))
                    .when(!self.view.medals.is_empty(), |d| d.child(Button::new("medal-reset-filter")
                        .small().link().label("清空搜索和筛选").on_click(cx.listener(|panel, _, window, cx| {
                            panel.filter = Filter::All;
                            panel.scroll.top();
                            panel.search.update(cx, |input, cx| input.set_value("", window, cx));
                            cx.notify();
                        })))))
            })
    }

    fn wall_footer(&self, c: Colors, cx: &mut Context<Self>) -> Div {
        let locked = self.busy() || self.closing || self.view.refreshed_at == 0;
        col().w_full().pr_3().pt_2().text_color(c.ink)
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
        let locked = self.busy() || self.closing || self.view.refreshed_at == 0;
        let day = medal::beijing_day(crate::model::now());
        let visible = std::rc::Rc::new(self.visible_indices(cx, day));
        let selection_rows = visible.clone();
        if locked || visible.is_empty() {
            self.selection.cancel_drag();
        }
        let scale = f32::from(window.rem_size()) / 16.;
        let measured = f32::from(self.scroll.state.viewport_bounds().size.width);
        let width = if measured > 0. {
            measured
        } else {
            ui_layout::content_width(f32::from(window.viewport_size().width), scale, false) * scale
        };
        let mode = self.view_mode;
        let (columns, height) = match mode {
            ViewMode::Cards => (ui_layout::card_columns(width - 12. * scale, scale, 288., 6), 320.),
            ViewMode::List => (1, if width / scale >= 840. { 144. } else { 250. }),
        };
        let rows = self.scroll.prepare(visible.len(), columns, px(height * scale), true);
        let hits = medal_selection::RowHits::default();
        let measured_rows = hits.clone();
        let wanted = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let row_sources = wanted.clone();
        // 操作区、数据和页尾共享可变行高的视口，窄窗口也能滚动到最后一个按钮。
        let content = self.scroll.render(cx.processor(move |panel, index: usize, _, cx| {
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
                    panel.preview_avatars.entry(medal.anchor).or_insert_with(|| {
                        Arc::new(Image::from_bytes(ImageFormat::Png, medal_avatar::preview_png(medal.anchor)))
                    });
                } else if !panel.closing && !medal.avatar_url.is_empty() {
                    row_sources.borrow_mut().push(medal.avatar_url.clone());
                }
            }
            panel.selectable_row(index, medals, locked, measured_rows.clone(), cx)
                .w_full().pr_3().text_color(c.ink)
                .when(mode == ViewMode::Cards, |row| {
                    row.grid().grid_cols(columns).gap_3().when(index < rows, |row| row.pb_3())
                })
                .when(mode == ViewMode::List, |row| row.flex().flex_col())
                .children(medals.iter().map(|&i| {
                    #[cfg(test)]
                    crate::ui_scroll::BUILT_ITEMS.with(|count| count.set(count.get() + 1));
                    let medal = &panel.view.medals[i];
                    let item = match mode {
                        ViewMode::Cards => panel.medal_card(medal, day, c, cx),
                        ViewMode::List => panel.medal_list_row(medal, day, width / scale, c, cx),
                    };
                    panel.highlight_medal(item, medal, day, c)
                })).into_any_element()
        }));
        // 在列表完成本帧测量后一次交付当前行，包含有限的测高缓冲行。
        let submit = cx.processor(move |panel, (), _, _| {
            if let Some(cache) = &mut panel.avatars {
                panel.avatar_retry = !cache.viewport(wanted.take());
            }
        });
        let content = div().size_full().child(content)
            .on_children_prepainted(move |_, window, cx| submit((), window, cx));
        let viewport = crate::ui_scroll::page_viewport(
            "medal-viewport",
            "medal-scrollbar",
            &self.scroll.state,
            content,
        );
        self.selection_overlay(viewport, hits, selection_rows, columns, c, cx).h_full()
    }
}

#[cfg(test)]
mod tests {
    use super::{auto_refresh_due, cache_label, empty_message, medal, progress_ratio, stored_progress, task_display, MedalState};

    #[test]
    fn entry_refresh_reuses_fresh_empty_walls_and_throttles_retries() {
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
        let mut state = MedalState { refreshed_at: 1000, auto_like: true, ..Default::default() };
        assert!(!auto_refresh_due(&state, None, 1030));
        state.saved_selection = Some(Default::default());
        assert!(!auto_refresh_due(&state, None, 1030));
        state.saved_selection = Some(std::sync::Arc::new([7].into()));
        assert!(!auto_refresh_due(&state, Some(1000), 1029));
        assert!(auto_refresh_due(&state, Some(1000), 1030));
    }

    #[test]
    fn empty_messages_separate_fetching_failure_empty_wall_and_filters() {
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
        assert_eq!(stored_progress(None), None);
        assert_eq!(stored_progress(Some(0)), None);
        assert_eq!(stored_progress(Some(5)), Some(("5/100".into(), 0.05)));
        assert_eq!(stored_progress(Some(125)), Some(("125/100".into(), 1.)));
    }

    #[test]
    fn task_bar_keeps_counts_and_respects_the_completion_flag() {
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
    fn medal_room_hint_respects_missing_rooms_preview_and_late_titles() {
        use super::{Medal, MedalPanel};
        let mut medal = Medal::default();
        assert_eq!(
            MedalPanel::medal_room_hint(&medal, false),
            "缺少房间号，无法打开直播间"
        );
        medal.room = 42;
        medal.room_title = "  ".into();
        assert_eq!(MedalPanel::medal_room_hint(&medal, false), "打开直播间 42");
        medal.room_title = " 晚间直播 ".into();
        assert_eq!(
            MedalPanel::medal_room_hint(&medal, false),
            "晚间直播\n打开直播间 42"
        );
        assert_eq!(
            MedalPanel::medal_room_hint(&medal, true),
            "晚间直播\n示例预览不打开外部直播间"
        );
    }
}
