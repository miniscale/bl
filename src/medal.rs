//! 按账号隔离的勋章墙缓存、默认只读的进页刷新与单轮任务。
//!
//! 点赞只在直播中执行，任务弹幕只在非直播状态执行；写入失败不自动重发。
//! 进度和当日亲密度以服务端证据为准，跨北京时间零点后停止旧批次。
use crate::{api::{num, text, Api, LIVE}, model::{now, room_id, Shared}, store};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)] use std::fs;
use std::{collections::{BTreeSet, HashMap, HashSet}, path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};

/// 工作线程发布状态，界面按 revision 读取变化；持锁期间不执行网络请求。
pub type SharedMedals = Arc<Mutex<MedalState>>;
/// 平台任务以北京时间划日，与日志采用的系统本地时区无关。
pub fn beijing_day(time: u64) -> u64 { time.saturating_add(8 * 3600) / 86400 }
fn flag(value: &Value) -> bool { value == true || value == 1 || value == "1" }
fn optional_num(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

pub(crate) struct RoomProfile {
    pub room: u64,
    pub live: Option<u64>,
    pub title: String,
}
pub(crate) async fn room_profile(api: &Api, anchor: u64) -> Result<RoomProfile> {
    let data = api.get(LIVE, "/room/v1/Room/getRoomInfoOld", &[("mid", anchor.to_string())]).await?;
    Ok(RoomProfile {
        room: num(&data["roomid"]),
        live: optional_num(&data["liveStatus"]).filter(|n| *n <= 2),
        title: text(&data["title"]).trim().chars().take(160).collect(),
    })
}

/// 服务端任务进度，缺少某类任务使用外层 Option 的 None 表示，不补造任务。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress { pub current: u64, pub target: u64, pub done: bool }
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tasks { pub like: Option<Progress>, pub watch: Option<Progress>, pub danmaku: Option<Progress> }
/// 仅提取已支持的任务类型；进度优先解析“当前/目标”，缺少数字时退回完成标记。
pub fn parse_tasks(data: &Value) -> Result<Tasks> {
    let list = data["task_info"].as_array().context("勋章任务详情格式异常")?;
    let mut tasks = Tasks::default();
    for task in list {
        let slot = match text(&task["jump_type"]) {
            "like" => &mut tasks.like, "watchLive" => &mut tasks.watch,
            "sendDanmu" => &mut tasks.danmaku, _ => continue,
        };
        let done = flag(&task["is_done"]);
        let title = text(&task["sub_title"]);
        let numbers = title.match_indices('/').find_map(|(index, _)| {
            let (left, right) = (&title[..index], &title[index + 1..]);
            let left = left.trim_end().rsplit(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
            let right = right.trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
            Some((left, right))
        });
        ensure!(numbers.is_some() || done || task["is_done"] == false || task["is_done"] == 0 || task["is_done"] == "0",
            "勋章任务详情格式异常：缺少有效进度及完成标记");
        let (current, target) = numbers.unwrap_or((u64::from(done), 1));
        *slot = Some(Progress { current, target, done: done || current >= target });
    }
    Ok(tasks)
}

/// 一个主播的勋章及各类观测。不同 day 字段记录证据日期，防止跨日复用旧进度。
/// live、lit、free 的 None 表示未知，不能据此宣称未开播、未点亮或亲密度为零。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Medal {
    pub anchor: u64, pub room: u64, pub name: String, pub medal_name: String, pub level: u64,
    pub avatar_url: String, pub wearing: bool,
    #[serde(skip)] pub room_title: String,
    pub intimacy: u64, pub next_intimacy: u64, pub today_feed: u64, pub day_limit: u64,
    pub live: Option<u64>, pub lit: Option<bool>, pub free: Option<u64>,
    pub wall_day: u64, pub free_day: u64, pub feed_day: u64, pub task_day: u64,
    pub tasks: Tasks, pub note: String,
}
impl Medal {
    pub fn light_label(&self) -> &'static str {
        match self.lit {
            Some(true) if self.free.unwrap_or(0) > 0 => "点亮·无法升级",
            Some(true) => "已点亮", Some(false) => "未点亮", None => "点亮待查",
        }
    }
    /// 仅接受当天墙数据的正向值或当天详情观测证据，不把旧日数值当成今日获得。
    pub fn got_feed_today(&self, day: u64) -> bool {
        self.feed_day == day || self.wall_day == day && self.today_feed > 0
    }
    pub fn apply_detail(&mut self, data: &Value, day: u64) -> Result<()> {
        // 先解析完整任务结构再变更状态；同一天 free 增长才可作为新增亲密度证据。
        let tasks = parse_tasks(data)?;
        if let Some(free) = optional_num(&data["free_intimacy"]) {
            if self.free_day == day && self.free.is_some_and(|old| free > old) { self.feed_day = day; }
            self.free = Some(free); self.free_day = day;
        }
        if optional_num(&data["today_feed"]).is_some_and(|n| n > 0) { self.feed_day = day; }
        if !data["light_source"].is_null() || !data["is_lighted"].is_null() {
            self.lit = Some(num(&data["light_source"]) > 0 || flag(&data["is_lighted"]));
        }
        self.tasks = tasks; self.task_day = day;
        Ok(())
    }
}
/// 主播 UID 是稳定去重身份；房间号可从官方链接补取，未知直播状态保持 None。
pub fn parse_wall(data: &Value, day: u64) -> Result<Vec<Medal>> {
    let list = data["list"].as_array().context("勋章墙接口返回格式异常")?;
    ensure!(list.len() <= 5000, "勋章墙超过5000项限制");
    let mut seen = HashSet::new(); let mut result = Vec::with_capacity(list.len());
    for item in list {
        ensure!(item.is_object(), "勋章墙存在无效条目");
        let info = &item["medal_info"];
        let anchor = optional_num(&info["target_id"]).or_else(|| optional_num(&item["target_id"])).unwrap_or(0);
        ensure!(anchor > 0, "勋章墙条目缺少主播UID");
        if !seen.insert(anchor) { continue; }
        let link = text(&item["link"]);
        let room = optional_num(&item["room_id"]).filter(|n| *n > 0)
            .or_else(|| link.strip_prefix("//live.bilibili.com/")
                .map_or_else(|| room_id(link), |tail| room_id(&format!("https://live.bilibili.com/{tail}"))))
            .unwrap_or(0);
        result.push(Medal { anchor, room,
            wearing: flag(&info["wearing_status"]),
            room_title: text(&item["room_title"]).trim().chars().take(160).collect(),
            name: text(&item["target_name"]).chars().take(100).collect(),
            avatar_url: text(&item["target_icon"]).chars().take(2048).collect(),
            medal_name: text(&info["medal_name"]).chars().take(50).collect(),
            level: num(&info["level"]), intimacy: num(&info["intimacy"]),
            next_intimacy: num(&info["next_intimacy"]), today_feed: num(&info["today_feed"]),
            day_limit: num(&info["day_limit"]), live: optional_num(&item["live_status"]).filter(|n| *n <= 2),
            lit: item["uinfo_medal"].get("is_light").filter(|v| !v.is_null()).map(flag),
            wall_day: day, feed_day: if num(&info["today_feed"]) > 0 { day } else { 0 }, ..Default::default() });
    }
    Ok(result)
}

/// 界面筛选只改变可见列表，不改变已保存选择或后台任务范围。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter { #[default] All, Selected, Live, NoFeed, Lit }
impl Filter {
    pub const ALL: [(Self, &'static str); 5] = [(Self::All, "全部"), (Self::Selected, "已选择"),
        (Self::Live, "直播中"), (Self::NoFeed, "今日未获取"), (Self::Lit, "已点亮")];
    pub fn matches(self, medal: &Medal, selected: &BTreeSet<u64>, day: u64) -> bool {
        match self { Self::All => true, Self::Selected => selected.contains(&medal.anchor),
            Self::Live => medal.live == Some(1), Self::NoFeed => !medal.got_feed_today(day),
            Self::Lit => medal.lit == Some(true) }
    }
}
/// 当前批次统计；sent 计开始尝试发送的次数，不等于官方任务完成数。
#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    pub done: usize, pub total: usize, pub ok: usize, pub skipped: usize, pub failed: usize,
    pub sent: usize, pub accepted: usize, pub rejected: usize, pub confirmed: usize, pub missing_room: usize,
    pub missing_task: usize, pub already_done: usize, pub write_kind: &'static str,
}
impl Stats {
    pub fn summary(&self) -> String {
        if self.write_kind.is_empty() { return String::new(); }
        let unit = if self.write_kind == "弹幕" { "条" } else { "次" };
        format!("{}尝试 {}{unit} · 已接受 {}{unit} · 已拒绝 {}{unit} · 结果未知 {}{unit} · 提交后确认完成 {} 位 · 原已完成 {} 位 · 无对应任务 {} 位 · 缺房间号 {} 位",
            self.write_kind, self.sent, self.accepted, self.rejected, self.sent.saturating_sub(self.accepted + self.rejected),
            self.confirmed, self.already_done, self.missing_task, self.missing_room)
    }
}
/// 当前账号的墙数据、选择草稿及任务运行状态；账号切换时选择与缓存均隔离。
#[derive(Clone, Debug)]
pub struct MedalState {
    pub uid: u64, pub account: String, pub medals: Vec<Medal>, pub selected: BTreeSet<u64>,
    // None 表示从未保存，Some(空集合) 表示用户明确保存了空选择。后台写盘不提交草稿。
    pub saved_selection: Option<Arc<BTreeSet<u64>>>, pub last_message: String, pub refreshed_at: u64,
    // 本地快照只用于展示。refreshed_at 仅在本次会话真正取得墙数据后赋值，空墙也算成功。
    pub cached_at: Option<u64>, pub sync_details: bool, pub auto_like: bool,
    pub status: String, pub running: bool, pub paused: bool, pub stats: Stats, pub revision: u64,
}
impl Default for MedalState {
    fn default() -> Self { Self { uid: 0, account: String::new(), medals: vec![], selected: BTreeSet::new(),
        saved_selection: None, last_message: String::new(), refreshed_at: 0, cached_at: None, sync_details: false, auto_like: false,
        status: "请先在“账号与数据”保存账号".into(), running: false, paused: false,
        stats: Stats::default(), revision: 0 } }
}

impl MedalState {
    pub fn auto_like_enabled(&self) -> bool {
        self.auto_like && self.saved_selection.as_ref().is_some_and(|ids| !ids.is_empty())
    }
    /// 短时间内切页复用已成功获取的墙。跨北京时间零点或系统时钟回拨后重新核对。
    pub fn needs_refresh(&self, time: u64) -> bool {
        self.refreshed_at == 0 || beijing_day(self.refreshed_at) != beijing_day(time)
            || time.checked_sub(self.refreshed_at).is_none_or(|age| age >= 300)
    }

    fn clear_account(&mut self) {
        self.uid = 0;
        self.account.clear();
        self.medals.clear();
        self.selected.clear();
        self.saved_selection = None;
        self.sync_details = false;
        self.auto_like = false;
        self.last_message.clear();
        self.refreshed_at = 0;
        self.cached_at = None;
        self.revision += 1;
    }
}

#[derive(Deserialize, Serialize)]
struct Cache {
    uid: u64, medals: Vec<Medal>, selected: BTreeSet<u64>, selection_saved: bool, last_message: String,
    #[serde(default)] sync_details: bool,
    #[serde(default)] auto_like: bool,
    #[serde(default)] refreshed_at: u64,
}
fn cache_path(dir: &Path, uid: u64) -> PathBuf { dir.join(format!("medals-{uid}.json")) }
fn load_cache(dir: &Path, uid: u64) -> Result<Option<Cache>> {
    let stored=crate::database::medal(dir,uid)?;
    let legacy=stored.is_none();
    let data=match stored {
        Some(data)=>data,
        None=>match store::read_limited(&cache_path(dir, uid), 8 * 1024 * 1024)? {Some(bytes)=>bytes,None=>return Ok(None)},
    };
    ensure!(data.len()<=8*1024*1024,"勋章缓存超过8MiB限制");
    let mut cache: Cache = serde_json::from_slice(&data).map_err(|_| anyhow::anyhow!("勋章缓存格式无效"))?;
    ensure!(uid > 0 && cache.uid == uid && cache.medals.len() <= 5000, "勋章缓存账号或数量异常");
    let mut anchors = HashSet::with_capacity(cache.medals.len());
    for medal in &mut cache.medals {
        ensure!(medal.anchor > 0 && anchors.insert(medal.anchor), "勋章缓存主播无效或重复");
        // 缓存中的直播状态和上轮操作提示都具有时效性。
        medal.live = None;
        medal.note.clear();
    }
    cache.selected.retain(|anchor| cache.selection_saved && anchors.contains(anchor));
    if legacy {crate::database::save_medal(dir,uid,&serde_json::to_vec(&cache)?,None)?;}
    Ok(Some(cache))
}
/// 按 UID 更新缓存，缓存仅用于展示。
pub fn save_cache(state: &MedalState) -> Result<()> {
    save_cache_to(state, &store::dir())
}
fn save_cache_to(state: &MedalState, dir: &Path) -> Result<()> {
    save_batch(state,dir,None)
}
fn save_batch(state:&MedalState,dir:&Path,action:Option<&str>)->Result<()> {
    ensure!(state.uid > 0 && state.refreshed_at > 0, "请先加载账号的勋章墙");
    // 序列化直接借用传入状态，避免再完整复制勋章墙；后台任务传入在锁外取得的快照。
    #[derive(Serialize)]
    struct CacheRef<'a> { uid:u64, medals:&'a [Medal], selected:&'a BTreeSet<u64>, selection_saved:bool, last_message:&'a str, refreshed_at:u64, sync_details:bool, auto_like:bool }
    let empty = BTreeSet::new();
    let cache = CacheRef { uid: state.uid, medals: &state.medals, sync_details: state.sync_details, auto_like: state.auto_like_enabled(),
        selected: state.saved_selection.as_deref().unwrap_or(&empty),
        selection_saved: state.saved_selection.is_some(), last_message: &state.last_message, refreshed_at: state.refreshed_at };
    let data = serde_json::to_vec(&cache)?;
    ensure!(data.len() <= 8 * 1024 * 1024, "勋章缓存超过8MiB限制");
    let batch=if let Some(action)=action {Some((action,serde_json::to_string(&state.stats)?))}else{None};
    crate::database::save_medal(dir,state.uid,&data,batch)
}

/// 每次点击只执行一个批次，没有定时自动点赞或自动发送任务弹幕的循环。
#[derive(Clone)]
pub enum Action { Enter, Refresh, Progress, Like, LikeSaved, Danmaku(String) }
impl Action {
    fn is_like(&self) -> bool { matches!(self, Self::Like | Self::LikeSaved) }
    pub fn is_refresh(&self) -> bool { matches!(self, Self::Refresh | Self::Enter) }
    pub fn title(&self) -> &'static str { match self {
        Self::Enter => "打开勋章墙", Self::Refresh => "刷新勋章墙", Self::Progress => "获取任务进度",
        Self::Like => "批量点赞", Self::LikeSaved => "快捷点赞", Self::Danmaku(_) => "发送任务弹幕",
    } }
}
pub fn validate_message(message: &str) -> Result<()> {
    ensure!(!message.trim().is_empty(), "请输入弹幕内容");
    ensure!(message.chars().count() <= 20 && !message.chars().any(char::is_control), "弹幕限20字，不能含换行或控制字符");
    Ok(())
}
/// 独立于抽奖监控的工作句柄，暂停可恢复，停止结束本轮；析构时等待线程收尾。
pub struct MedalRunner { stop: Arc<AtomicBool>, paused: Arc<AtomicBool>, thread: Option<std::thread::JoinHandle<()>> }
impl MedalRunner {
    pub fn start(api: Api, state: SharedMedals, logs: Shared, action: Action) -> Result<Self> {
        Self::start_in(api, state, logs, action, store::dir())
    }
    fn start_in(api: Api, state: SharedMedals, logs: Shared, action: Action, cache_dir: PathBuf) -> Result<Self> {
        // 启动时固定账号、选择和日期；运行中改变勾选不会扩大本轮目标。
        let (uid, selected) = {
            let state = state.lock().unwrap();
            ensure!(!state.running, "已有勋章任务正在执行");
            if action.is_refresh() || matches!(action, Action::LikeSaved) {
                (state.uid, BTreeSet::new())
            } else {
                ensure!(state.uid > 0 && state.refreshed_at > 0, "请先刷新勋章墙");
                ensure!(!state.selected.is_empty(), "请先勾选主播");
                (state.uid, state.selected.clone())
            }
        };
        if let Action::Danmaku(message) = &action { validate_message(message)?; }
        let stop = Arc::new(AtomicBool::new(false)); let paused = Arc::new(AtomicBool::new(false));
        let write_pause = paused.clone();
        let like_wall = (action.is_like() || matches!(action, Action::Enter)).then(|| state.clone());
        let batch_day = beijing_day(now());
        let api = api.with_stop(stop.clone())?.with_logs(logs.clone()).with_pause(paused.clone()).with_write_guard(Arc::new(move || {
            ensure!(!write_pause.load(Ordering::Relaxed), "勋章任务已暂停，未发送请求");
            ensure!(beijing_day(now()) == batch_day, "勋章任务已跨日，取消未发送请求");
            // 排队或暂停也可能让开播快照过期，在真正发送前再检查一次时间。
            if let Some(wall) = &like_wall {
                ensure!(!wall.lock().unwrap().needs_refresh(now()), "开播状态已过期，未发送点赞");
            }
            Ok(())
        }));
        let mut worker = Worker { api, state: state.clone(), logs, stop: stop.clone(), paused: paused.clone(), day: batch_day, cache_dir };
        {
            let mut state = state.lock().unwrap();
            ensure!(!state.running, "已有勋章任务正在执行");
            state.running = true; state.paused = false;
            state.status = format!("{}：正在验证账号…", action.title()); state.stats = Stats::default(); state.revision += 1;
        }
        let thread_result = std::thread::Builder::new().name("bili-medals".into()).spawn(move || {
            let outcome = (|| -> Result<()> {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                let result = runtime.block_on(worker.run(action.clone(), uid, selected));
                // 业务处理已结束；限制运行时清理等待，避免系统 DNS 阻塞让界面一直显示停止中。
                runtime.shutdown_timeout(Duration::from_secs(1));
                result
            })();
            let stopped = worker.stop.load(Ordering::Relaxed);
            let snapshot = {
                let mut state = worker.state.lock().unwrap();
                // 失败或取消的刷新不写盘。其他批次仍需保存已取得的部分进度。
                let refreshing = action.is_refresh() && state.stats.write_kind.is_empty();
                let save = state.refreshed_at > 0 && (outcome.is_ok() || !refreshing);
                if let Err(error) = outcome {
                    state.status = if stopped { "勋章任务已停止，已发出请求的响应已保留".into() }
                        else if refreshing { format!("刷新失败：{error:#}。可点击“刷新勋章墙”重试") }
                        else { format!("{}中断：{error:#}", action.title()) };
                    if refreshing && state.refreshed_at > 0 {
                        state.status.push_str(" · 已保留上次结果");
                    }
                    if stopped { worker.progress_log(&state.status); } else { worker.log(&state.status); }
                }
                state.paused = false; state.revision += 1;
                save.then(|| state.clone())
            };
            // 大勋章墙的序列化与写盘在共享锁外完成，避免阻塞界面读取。
            // 缓存保存结束前仍保持 running，防止新批次与旧批次持久化交叉。
            let saved = snapshot.as_ref().map_or(Ok(()), |s| save_batch(s, &worker.cache_dir,Some(action.title())));
            let mut state = worker.state.lock().unwrap();
            state.running = false; state.paused = false; state.revision += 1;
            if let Err(error) = saved {
                state.status.push_str(&format!("；缓存保存失败：{error:#}"));
                worker.logs.lock().unwrap().log(&state.status);
            }
        });
        let thread = match thread_result {
            Ok(thread) => thread,
            Err(error) => { let mut state = state.lock().unwrap(); state.running = false; state.status = "创建勋章任务线程失败".into(); state.revision += 1; return Err(error.into()); }
        };
        Ok(Self { stop, paused, thread: Some(thread) })
    }
    pub fn pause(&self, value: bool) { self.paused.store(value, Ordering::Relaxed); }
    pub fn stop(&self) { self.stop.store(true, Ordering::Relaxed); }
    pub fn finished(&self) -> bool { self.thread.as_ref().is_none_or(|t| t.is_finished()) }
}
impl Drop for MedalRunner {
    fn drop(&mut self) { self.stop(); if let Some(thread) = self.thread.take() { let _ = thread.join(); } }
}
struct Worker { api: Api, state: SharedMedals, logs: Shared, stop: Arc<AtomicBool>, paused: Arc<AtomicBool>, day: u64, cache_dir: PathBuf }
impl Worker {
    fn log(&self, message: impl AsRef<str>) { self.logs.lock().unwrap().log(format!("勋章墙 · {}", message.as_ref())); }
    fn progress_log(&self, message: impl AsRef<str>) {
        self.logs.lock().unwrap().event_with(crate::logging::LogEvent::Medal, |_| format!("勋章墙 · {}", message.as_ref()));
    }
    /// 暂停期间短周期等待，同时持续检查停止和跨日，避免旧批次恢复后继续写入。
    async fn ready(&self) -> Result<()> {
        loop {
            ensure!(!self.stop.load(Ordering::Relaxed), "勋章任务已停止");
            ensure!(beijing_day(now()) == self.day, "已跨北京时间零点，请刷新勋章墙后重新执行");
            if !self.paused.load(Ordering::Relaxed) { return Ok(()); }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    /// 只累计未暂停的等待时段；分段等待保证暂停、停止和跨日检查及时生效。
    async fn delay(&self, milliseconds: u64) -> Result<()> {
        let mut left = Duration::from_millis(milliseconds);
        while !left.is_zero() {
            self.ready().await?;
            let part = left.min(Duration::from_millis(50));
            tokio::time::sleep(part).await;
            if !self.paused.load(Ordering::Relaxed) { left = left.saturating_sub(part); }
        }
        self.ready().await
    }
    fn update(&self, anchor: u64, f: impl FnOnce(&mut Medal)) {
        let mut state = self.state.lock().unwrap();
        if let Some(medal) = state.medals.iter_mut().find(|m| m.anchor == anchor) { f(medal); }
        state.revision += 1;
    }
    async fn detail(&self, anchor: u64) -> Result<Tasks> {
        self.ready().await?;
        let data = self.api.medal_detail(anchor).await?;
        ensure!(beijing_day(now()) == self.day, "任务详情已跨日，请刷新后重试");
        let tasks = parse_tasks(&data)?;
        let mut result = Ok(());
        self.update(anchor, |medal| { result = medal.apply_detail(&data, self.day); });
        result?; Ok(tasks)
    }
    async fn room(&self, anchor: u64) -> Result<(u64, u64)> {
        self.ready().await?;
        let profile = room_profile(&self.api, anchor).await?;
        let room = profile.room;
        let live = profile.live.context("直播状态未知，跳过操作")?;
        ensure!(room > 0, "无法获取房间号");
        self.update(anchor, |medal| { medal.room = room; medal.live = Some(live); });
        Ok((room, live))
    }
    /// 只在后台线程读取一次，发布快照后再等待账号限速和网络响应。
    fn restore_cache(&self, uid: u64) {
        {
            let mut state = self.state.lock().unwrap();
            if state.uid == uid && (state.cached_at.is_some() || state.refreshed_at > 0) { return; }
            if state.uid != uid { state.clear_account(); }
        }
        let cache = match load_cache(&self.cache_dir, uid) {
            Ok(Some(cache)) => cache,
            Ok(None) => return,
            Err(error) => {
                self.log(format!("本地勋章缓存不可用，将重新读取官方数据：{error:#}"));
                return;
            }
        };
        let mut state = self.state.lock().unwrap();
        state.uid = uid;
        state.cached_at = Some(cache.refreshed_at);
        state.saved_selection = cache.selection_saved.then(|| Arc::new(cache.selected.clone()));
        state.sync_details = cache.sync_details;
        state.auto_like = cache.auto_like && !cache.selected.is_empty();
        state.selected = cache.selected;
        state.last_message = cache.last_message;
        state.medals = cache.medals;
        state.status = "正在后台更新勋章墙…".into();
        state.revision += 1;
    }
    async fn refresh(&mut self, uid: u64) -> Result<()> {
        self.load_wall(uid, false).await
    }
    async fn load_wall(&mut self, uid: u64, keep_notes: bool) -> Result<()> {
        self.ready().await?;
        let data = self.api.medal_wall(uid).await?;
        let received = now();
        self.ready().await?;
        let mut medals = parse_wall(&data, self.day)?;
        let mut state = self.state.lock().unwrap();
        ensure!(state.uid == 0 || state.uid == uid, "勋章墙账号已变化");
        // 墙接口与详情接口提供的字段不同，按主播合并有效信息，并限制任务进度为同一天。
        let previous: HashMap<_, _> = state.medals.iter().map(|m| (m.anchor, m)).collect();
        for medal in &mut medals {
            if let Some(old) = previous.get(&medal.anchor) {
                if keep_notes { medal.note.clone_from(&old.note); }
                medal.free = old.free; medal.free_day = old.free_day;
                if old.got_feed_today(self.day) { medal.feed_day = self.day; }
                if medal.lit.is_none() { medal.lit = old.lit; }
                if medal.avatar_url.is_empty() { medal.avatar_url.clone_from(&old.avatar_url); }
                // 本轮房间身份必须来自新墙，不能用旧缓存补出写入目标。
                if old.task_day == self.day { medal.tasks = old.tasks.clone(); medal.task_day = old.task_day; }
            }
        }
        // 仅首次且从未保存选择时默认选中直播主播；已保存空选择也必须尊重。
        if state.refreshed_at == 0 && state.saved_selection.is_none() {
            state.selected = medals.iter().filter(|m| m.live == Some(1)).map(|m| m.anchor).collect();
        } else {
            let present: HashSet<_> = medals.iter().map(|m| m.anchor).collect();
            state.selected.retain(|anchor| present.contains(anchor));
            if let Some(saved) = &mut state.saved_selection {
                Arc::make_mut(saved).retain(|anchor| present.contains(anchor));
            }
            state.auto_like = state.auto_like_enabled();
        }
        state.uid = uid; state.medals = medals; state.refreshed_at = received; state.cached_at = None;
        if !keep_notes { state.status = format!("已加载 {} 个勋章，已选 {} 个主播", state.medals.len(), state.selected.len()); }
        state.revision += 1;
        Ok(())
    }
    async fn run(&mut self, action: Action, expected_uid: u64, selected: BTreeSet<u64>) -> Result<()> {
        let batch_started = std::time::Instant::now();
        self.ready().await?;
        let refresh = action.is_refresh();
        let local_uid = self.api.local_medal_uid();
        if refresh {
            if let Some(uid) = local_uid { self.restore_cache(uid); }
        }
        let nav = self.api.nav().await?;
        let uid = num(&nav["mid"]);
        if nav["isLogin"] != true || uid == 0 {
            self.state.lock().unwrap().clear_account();
            anyhow::bail!("Cookie已过期或未登录，请更新账号");
        }
        if let Err(error) = self.api.check_uid(uid) {
            self.state.lock().unwrap().clear_account();
            return Err(error);
        }
        let quick = matches!(action, Action::LikeSaved);
        let cold_start = expected_uid == 0 && (quick || refresh);
        if !matches!(action, Action::Refresh) && !cold_start && expected_uid != uid {
            self.state.lock().unwrap().clear_account();
            anyhow::bail!("账号已变化，请重新刷新勋章墙");
        }
        if quick || (refresh && local_uid.is_none()) { self.restore_cache(uid); }
        // 首次进页须等服务端确认账号后，才允许从该账号缓存升级为快捷点赞。
        let automatic = matches!(action, Action::Enter) && self.state.lock().unwrap().auto_like_enabled();
        let action = if automatic { Action::LikeSaved } else { action };
        let quick = matches!(action, Action::LikeSaved);
        let selected = if quick {
            let state = self.state.lock().unwrap();
            state.saved_selection.as_deref().cloned().unwrap_or_default()
        } else { selected };
        {
            let mut state = self.state.lock().unwrap();
            state.account = text(&nav["uname"]).to_owned();
            if !matches!(action, Action::Progress) { state.status = "正在更新勋章墙…".into(); }
            state.revision += 1;
        }
        if action.is_refresh() {
            self.refresh(uid).await?;
            self.sync_selected_details().await?;
            let state = self.state.lock().unwrap(); self.progress_log(&state.status); return Ok(());
        }
        // 从整墙快照固定本轮名单。弹幕还需在真正发送前逐条复核。
        if !matches!(action, Action::Progress) { self.refresh(uid).await?; }
        if quick && selected.is_empty() { anyhow::bail!("当前账号没有已保存的主播，请先勾选并保存选择"); }
        let medals = {
            let mut state = self.state.lock().unwrap();
            let mut queue = Vec::new();
            let mut missing_room = 0;
            for row in state.medals.iter_mut().filter(|m| selected.contains(&m.anchor)) {
                let reason = match (&action, row.live) {
                    (Action::Progress, _) => None,
                    (_, None) => Some("直播状态未知"),
                    (Action::Danmaku(_), Some(1)) => Some("正在直播"),
                    (Action::Danmaku(_), _) => None,
                    (_, Some(1)) if row.room == 0 => { missing_room += 1; Some("最新勋章墙缺少房间号") },
                    (_, Some(1)) => None,
                    _ => Some("未开播或轮播"),
                };
                if let Some(reason) = reason { row.note = format!("未入队 · {reason}"); }
                else { queue.push(row.clone()); }
            }
            state.stats.missing_room = missing_room;
            state.stats.write_kind = if action.is_like() { "点赞" } else if matches!(action, Action::Danmaku(_)) { "弹幕" } else { "" };
            queue
        };
        let excluded = selected.len().saturating_sub(medals.len());
        let selection = format!("已选 {} 位，符合条件 {} 位，未入队 {excluded} 位", selected.len(), medals.len());
        self.progress_log(format!("{} · {selection}", action.title()));
        { let mut state = self.state.lock().unwrap(); state.stats.total = medals.len();
            if let Action::Danmaku(message) = &action { state.last_message = message.clone(); }
            state.status = format!("{} · {selection} · 已耗时 {} 秒", action.title(), batch_started.elapsed().as_secs());
            state.revision += 1; }
        // 冷却期间停止整批，未开始的主播不计为失败，也不在冷却结束时重放。
        let mut live_rooms = None;
        for (index, medal) in medals.iter().enumerate() {
            if self.api.cooldown_seconds() > 0 { break; }
            self.ready().await?;
            if self.api.cooldown_seconds() > 0 { break; }
            if action.is_like() && self.state.lock().unwrap().needs_refresh(now()) {
                self.load_wall(uid, true).await?;
                let state = self.state.lock().unwrap();
                ensure!(!state.needs_refresh(now()), "开播状态已过期，请重新开始");
                live_rooms = Some(state.medals.iter().filter(|m| m.live == Some(1) && m.room > 0)
                    .map(|m| (m.anchor, m.room)).collect::<HashMap<_, _>>());
            }
            let changed = live_rooms.as_ref().is_some_and(|rooms| rooms.get(&medal.anchor) != Some(&medal.room));
            {
                let mut state = self.state.lock().unwrap();
                state.status = format!("{} {}/{} · 当前：{} · 已耗时 {} 秒", action.title(),
                    state.stats.done + 1, state.stats.total,
                    if medal.name.is_empty() { format!("UID {}", medal.anchor) } else { medal.name.clone() },
                    batch_started.elapsed().as_secs());
                state.revision += 1;
            }
            let result = match &action {
                Action::Progress => self.detail(medal.anchor).await.map(|_| true),
                Action::Like | Action::LikeSaved if changed => Ok(false),
                Action::Like | Action::LikeSaved => self.like(uid, medal).await,
                Action::Danmaku(message) => self.send(medal, message, index + 1 == medals.len()).await,
                Action::Refresh | Action::Enter => unreachable!(),
            };
            let progress = {
                let state = self.state.lock().unwrap();
                state.medals.iter().find(|m| m.anchor == medal.anchor && m.task_day == self.day)
                    .and_then(|m| if action.is_like() { m.tasks.like.as_ref() } else { m.tasks.danmaku.as_ref() })
                    .map(|p| p.done)
            };
            let note = match &result {
                Ok(true) if !matches!(action, Action::Progress) => match progress {
                    Some(true) => "请求已接受 · 已确认任务完成".into(),
                    Some(false) => "请求已接受 · 官方进度尚未完成".into(),
                    None => "请求已接受 · 任务进度待确认".into(),
                },
                Ok(true) => format!("{}完成", action.title()),
                Ok(false) if changed => "开播状态或房间已变化，已跳过".into(),
                Ok(false) if progress == Some(true) => "今日任务已完成，已跳过".into(),
                Ok(false) => "接口未返回对应任务，已跳过".into(),
                Err(error) => format!("{}失败：{error:#}", action.title()),
            };
            let message = format!("{}：{note}", medal.name);
            if result.is_err() { self.log(message); } else { self.progress_log(message); }
            // 进度条已表达本次查询结果，成功时同时移除上一轮的失败提示。
            self.update(medal.anchor, |row| {
                if matches!(&action, Action::Progress) && result.is_ok() {
                    row.note.clear();
                } else {
                    row.note = note;
                }
            });
            { let mut state = self.state.lock().unwrap();
                state.stats.done += 1;
                if !changed && !matches!(action, Action::Progress) {
                    match (&result, progress) {
                        (Ok(true), Some(true)) => state.stats.confirmed += 1,
                        (Ok(false), Some(true)) => state.stats.already_done += 1,
                        (Ok(false), _) => state.stats.missing_task += 1,
                        _ => {}
                    }
                }
                match result { Ok(true) => state.stats.ok += 1, Ok(false) => state.stats.skipped += 1, Err(_) => state.stats.failed += 1 }
                let s = &state.stats;
                state.status = format!("{} {}/{} 位 · 处理成功 {} / 跳过 {} / 异常 {} · 未入队 {excluded} · 已耗时 {} 秒",
                    action.title(), s.done, s.total, s.ok, s.skipped, s.failed, batch_started.elapsed().as_secs());
                state.revision += 1;
            }
        }
        if action.is_like() && self.api.cooldown_seconds() == 0 && self.state.lock().unwrap().stats.sent > 0 {
            self.ready().await?;
            let refresh_note = match self.load_wall(uid, true).await {
                Ok(()) => " · 整墙已刷新".to_owned(),
                Err(error) => format!(" · 整墙刷新失败，已保留结果：{error:#}"),
            };
            self.state.lock().unwrap().status.push_str(&refresh_note);
        }
        if automatic && self.api.cooldown_seconds() == 0 {
            let summary = self.state.lock().unwrap().status.clone();
            // 本轮点赞已经查询过的主播不重复查询，避免覆盖提交结果及多余排队。
            let checked = medals.iter().map(|m| m.anchor).collect();
            self.sync_details_except(&checked).await?;
            let mut state = self.state.lock().unwrap();
            if state.status != summary { state.status = format!("{summary} · {}", state.status); }
        }
        ensure!(!self.stop.load(Ordering::Relaxed), "勋章任务已停止");
        let mut state = self.state.lock().unwrap();
        if !state.stats.write_kind.is_empty() { self.progress_log(state.stats.summary()); }
        let remaining = self.api.cooldown_seconds();
        if remaining > 0 {
            let pending = state.stats.total - state.stats.done;
            state.status.push_str(&format!(" · 风控冷却剩余约 {remaining} 秒，本轮停止，{pending} 位未执行"));
            self.log(&state.status);
        } else {
            state.status.push_str(" · 本轮结束");
            self.progress_log(&state.status);
        }
        state.revision += 1;
        Ok(())
    }
    async fn sync_selected_details(&self) -> Result<()> {
        self.sync_details_except(&HashSet::new()).await
    }
    async fn sync_details_except(&self, checked: &HashSet<u64>) -> Result<()> {
        let anchors: Vec<_> = {
            let state = self.state.lock().unwrap();
            if !state.sync_details { return Ok(()); }
            state.medals.iter().filter(|m| state.selected.contains(&m.anchor) && m.free.unwrap_or(0) > 0 && !checked.contains(&m.anchor))
                .map(|m| m.anchor).collect()
        };
        if anchors.is_empty() { return Ok(()); }
        let (mut ok, mut failed) = (0, 0);
        for anchor in &anchors {
            self.ready().await?;
            if self.api.cooldown_seconds() > 0 { break; }
            {
                let mut state = self.state.lock().unwrap();
                state.status = format!("同步已选主播明细 {}/{}", ok + failed + 1, anchors.len());
                state.revision += 1;
            }
            match self.detail(*anchor).await {
                Ok(_) => ok += 1,
                Err(error) => {
                    self.ready().await?;
                    failed += 1;
                    self.update(*anchor, |m| m.note = format!("同步明细失败：{error:#}"));
                }
            }
        }
        let mut state = self.state.lock().unwrap();
        state.status = format!("勋章墙已刷新 · 明细成功 {ok} / 失败 {failed} / 未执行 {}", anchors.len() - ok - failed);
        if self.api.cooldown_seconds() > 0 { state.status.push_str(" · 账号冷却中"); }
        state.revision += 1;
        Ok(())
    }
    async fn sync_after_write(&self, medal: &Medal) {
        // 只有新的服务端响应能确认任务进度，不能因写接口返回成功就在本地补满任务。
        if self.stop.load(Ordering::Relaxed) || self.api.cooldown_seconds() > 0 { return; }
        if let Err(error) = self.detail(medal.anchor).await { self.log(format!("{}：请求已处理，进度刷新失败：{error:#}", medal.name)); }
    }
    async fn like(&self, uid: u64, medal: &Medal) -> Result<bool> {
        // 使用本轮最新勋章墙的直播状态和房间号；未知、未开播或缺房间号一律不发请求。
        if medal.live != Some(1) { return Ok(false); }
        let room = medal.room;
        ensure!(room > 0, "最新勋章墙未提供有效房间号，请刷新后重试");
        let tasks = self.detail(medal.anchor).await?;
        let Some(task) = tasks.like else { return Ok(false); };
        if task.done { return Ok(false); }
        if let Err(error) = self.api.medal_heartbeat(room).await {
            if self.api.cooldown_seconds() > 0 { return Err(error).context("心跳触发冷却，未发送点赞"); }
            self.log(format!("{}：观看心跳未确认：{error:#}", medal.name));
        }
        self.delay(jitter(800, 701)).await?;
        // 已有任务快照在写入后可能过时，先标为待刷新，后续查询再确认真实进度。
        self.update(medal.anchor, |row| row.task_day = 0);
        let started = Arc::new(AtomicBool::new(false));
        let result = self.api.with_write_started(started.clone()).like_medal(uid, room, medal.anchor, jitter(300, 6)).await;
        self.count_sent(&started, &result);
        self.sync_after_write(medal).await;
        // 响应丢失或被拒绝都消耗本次尝试，不在本轮自动重发 POST。
        result?;
        Ok(true)
    }
    fn count_sent(&self, started: &AtomicBool, result: &Result<()>) {
        if started.load(Ordering::Relaxed) {
            let mut state = self.state.lock().unwrap();
            state.stats.sent += 1;
            match result {
                Ok(()) => state.stats.accepted += 1,
                Err(error) if error.is::<crate::api::MedalRejected>() => state.stats.rejected += 1,
                Err(_) => {}
            }
            state.revision += 1;
        }
    }
    async fn send(&self, medal: &Medal, message: &str, last_host: bool) -> Result<bool> {
        if !matches!(medal.live, Some(0 | 2)) { return Ok(false); }
        let tasks = self.detail(medal.anchor).await?;
        let Some(task) = tasks.danmaku else { return Ok(false); };
        if task.done { return Ok(false); }
        let missing = task.target.saturating_sub(task.current);
        ensure!(missing <= 20, "弹幕任务缺口超过20条，请核对官方任务后再试");
        let mut expected_room = medal.room;
        for index in 0..missing {
            self.ready().await?;
            // 长批次或暂停期间直播状态可能变化，每条弹幕前都重新确认目标房间仍未开播。
            let (room, live) = self.room(medal.anchor).await?;
            ensure!(expected_room == 0 || room == expected_room, "主播房间号已变化，请重新刷新任务");
            expected_room = room;
            ensure!(live != 1, "主播已开播，已停止该主播的弹幕任务");
            self.update(medal.anchor, |row| row.task_day = 0);
            let started = Arc::new(AtomicBool::new(false));
            let result = self.api.with_write_started(started.clone()).medal_danmaku(room, message).await;
            self.count_sent(&started, &result);
            if let Err(error) = result {
                self.sync_after_write(medal).await;
                return Err(error).context("该主播剩余弹幕已停止，不自动重发");
            }
            // 末位主播的最后一条之后只需核对进度，仍受账号共享间隔约束。
            if last_host && index + 1 == missing {
                self.sync_after_write(medal).await;
                break;
            }
            if let Err(error) = self.delay(jitter(5000, 2001)).await {
                self.log(format!("{}：本条弹幕已被接口接受，剩余任务未继续", medal.name));
                return Err(error);
            }
            let updated = self.detail(medal.anchor).await?;
            if updated.danmaku.is_none_or(|progress| progress.done) { break; }
        }
        Ok(true)
    }
}
/// 基于当前纳秒值生成轻量间隔扰动，范围为 [base, base + span)，不用于安全随机数。
fn jitter(base: u64, span: u64) -> u64 {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_nanos();
    base + u64::from(nanos) % span
}

/// 仅构造内存预览数据，不读取真实账号、缓存或提交任务请求。
pub fn preview_state() -> MedalState {
    let day = beijing_day(now());
    let medals = (0..6).map(|i| Medal { anchor: 20001 + i, room: 10001 + i,
        room_title: format!("直播预览 · 第 {} 期", i + 1),
        name: ["星河放映厅", "午后音乐台", "游戏研究所", "猫咪观察室", "手作小铺", "周末杂谈"][i as usize].into(),
        medal_name: ["星河", "音符", "游戏", "猫爪", "手作", "周末"][i as usize].into(),
        level: 8 + i, intimacy: 120 + i * 50, next_intimacy: 1500, today_feed: if i % 2 == 0 { 100 } else { 0 }, day_limit: 1500,
        live: Some(if i < 2 { 1 } else { 0 }), lit: Some(i % 3 != 0), free: Some(i * 10), wall_day: day, wearing: i == 0,
        task_day: day, tasks: Tasks { like: Some(Progress { current: if i == 0 { 300 } else { 0 }, target: 300, done: i == 0 }),
            watch: Some(Progress { current: 5 + i, target: 30, done: false }), danmaku: Some(Progress { current: i % 3, target: 3, done: false }) }, ..Default::default() }).collect();
    MedalState { uid: 123456, account: "示例账号".into(), medals, selected: [20001, 20002].into_iter().collect(),
        refreshed_at: now(), status: "示例勋章墙 · 点赞与弹幕按钮在预览中禁用".into(), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test] fn task_progress_accepts_flags_numbers_and_missing_titles() {
        let tasks = parse_tasks(&json!({"task_info":[
            {"jump_type":"like","sub_title":"已点赞 120 / 300 次","is_done":0},
            {"jump_type":"watchLive","sub_title":"30/30","is_done":false},
            {"jump_type":"sendDanmu","is_done":"1"}, {"jump_type":"gift","sub_title":"0/1"}]})).unwrap();
        assert_eq!(tasks.like, Some(Progress { current:120, target:300, done:false }));
        assert!(tasks.watch.unwrap().done); assert!(tasks.danmaku.unwrap().done);
        assert!(parse_tasks(&json!({})).is_err());
    }
    #[test] fn wall_is_deduplicated_and_unknown_live_stays_unknown() {
        let row = json!({"medal_info":{"target_id":"12","medal_name":"测试","level":7},"link":"https://live.bilibili.com/456?x=1","live_status":"1","target_icon":"//i0.hdslb.com/bfs/face/sample.jpg"});
        let rows = parse_wall(&json!({"list":[row.clone(),row,{"target_id":13}]}),99).unwrap();
        assert_eq!(rows.len(),2);assert_eq!(rows[0].room,456);assert_eq!(rows[0].live,Some(1));assert_eq!(rows[1].live,None);
        assert_eq!(rows[0].avatar_url,"//i0.hdslb.com/bfs/face/sample.jpg");
        assert!(serde_json::from_str::<Medal>(r#"{"anchor":12}"#).unwrap().avatar_url.is_empty());
        assert!(parse_wall(&json!({"list":[{}]}),99).is_err());
    }
    #[test] fn feed_requires_same_day_evidence_and_light_can_turn_off() {
        let mut row = Medal::default();
        row.apply_detail(&json!({"task_info":[],"free_intimacy":40,"is_lighted":1}),10).unwrap();
        assert!(!row.got_feed_today(10));assert_eq!(row.lit,Some(true));
        row.apply_detail(&json!({"task_info":[],"free_intimacy":45}),10).unwrap();assert!(row.got_feed_today(10));
        assert!(!row.got_feed_today(11));
        row.apply_detail(&json!({"task_info":[],"free_intimacy":60,"is_lighted":0,"light_source":0}),11).unwrap();
        assert!(!row.got_feed_today(11));assert_eq!(row.lit,Some(false));
        row.apply_detail(&json!({"task_info":[],"today_feed":1}),11).unwrap();assert!(row.got_feed_today(11));
    }
    #[test] fn beijing_midnight_ignores_system_timezone() {
        assert_eq!(beijing_day(57599),0);assert_eq!(beijing_day(57600),1);
    }
    #[test] fn message_limits_and_filtering() {
        assert!(validate_message("晚上好").is_ok());assert!(validate_message("  ").is_err());
        assert!(validate_message(&"字".repeat(21)).is_err());assert!(validate_message("a\nb").is_err());
        let state=preview_state();assert!(Filter::Selected.matches(&state.medals[0],&state.selected,beijing_day(now())));
        assert!(!Filter::Live.matches(&state.medals[2],&state.selected,beijing_day(now())));
    }
    #[test] fn paused_delay_stops_and_cannot_send() {
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let stop=Arc::new(AtomicBool::new(false));let paused=Arc::new(AtomicBool::new(true));
            let worker=Worker{api:Api::new(String::new(),stop.clone()).unwrap(),state:Arc::new(Mutex::new(MedalState::default())),logs:Arc::new(Mutex::new(Default::default())),stop:stop.clone(),paused,day:beijing_day(now()),cache_dir:std::env::temp_dir()};
            assert!(tokio::time::timeout(Duration::from_millis(100),worker.delay(10)).await.is_err());
            stop.store(true,Ordering::Relaxed);assert!(worker.ready().await.is_err());
        });
    }
}
#[cfg(test)]
#[path = "medal_worker_tests.rs"]
mod worker_tests;
