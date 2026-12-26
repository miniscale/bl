//! 按账号隔离的勋章墙缓存、默认只读的进页刷新与单轮任务。
//!
//! 进页时可先显示本地墙。核实登录账号后，只有已开启快捷点赞且保存名单仍有待查项才转入点赞流程。
//! 点赞要求墙上明确标记为直播中，弹幕逐条复核房间处于未开播或轮播状态。已开始的写入失败后不重发。
//! 每批固定一个北京时间日期，等待结束、接收详情和实际写入前都要防止把两天的进度算在一起。
//! 数据解析与合并在本模块集中处理；面板只提交带账号、日期和版本的目标名单，不直接驱动逐人写入。
//! 缓存负责恢复展示与用户偏好，工作器负责核实身份和写入条件；提交结果与奖励到账分别取证。
use crate::{
    api::{num, text, Api, LIVE},
    model::{now, room_id, Shared},
    notification::{TaskKind, TaskPhase, TaskProgress},
    store,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use std::fs;
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// 工作线程发布状态，界面按 revision 读取变化；持锁期间不执行网络请求。
pub type SharedMedals = Arc<Mutex<MedalState>>;
/// 平台任务以北京时间划日，与日志采用的系统本地时区无关。
pub fn beijing_day(time: u64) -> u64 {
    time.saturating_add(8 * 3600) / 86400
}
fn flag(value: &Value) -> bool {
    value == true || value == 1 || value == "1"
}
fn optional_num(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

// 房间查询保留直播状态的可选性；房间号存在只能授权跳转，任务还要核对直播状态和原主播身份。
struct RoomProfile {
    room: u64,
    live: Option<u64>,
    title: String,
}
const DANMAKU_ROOM_TTL: Duration = Duration::from_secs(5);
// 同时限制官方缺口与本轮尝试预算，服务端进度滞后时也不会无限补发。
pub(crate) const MAX_DANMAKU_PER_HOST: u64 = 20;

async fn room_profile(api: &Api, anchor: u64) -> Result<RoomProfile> {
    let data = api
        .get(
            LIVE,
            "/room/v1/Room/getRoomInfoOld",
            &[("mid", anchor.to_string())],
        )
        .await?;
    Ok(RoomProfile {
        room: num(&data["roomid"]),
        live: optional_num(&data["liveStatus"]).filter(|n| *n <= 2),
        title: text(&data["title"]).trim().chars().take(160).collect(),
    })
}

/// 仅在用户点击且没有房间号时查询。跳转不要求主播正在直播，也不更新任务使用的状态。
pub(crate) async fn lookup_link_room(api: &Api, anchor: u64) -> Result<u64> {
    ensure!(anchor > 0, "缺少主播 UID");
    if let Some(read) = api.recent_room(anchor, 0) {
        return Ok(read.room);
    }
    let room = room_profile(api, anchor).await?.room;
    ensure!(room > 0, "未查到该主播的直播间");
    Ok(room)
}

/// 服务端任务进度，缺少某类任务使用外层 Option 的 None 表示，不补造任务。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub current: u64,
    pub target: u64,
    pub done: bool,
}
impl Progress {
    // 每个剩余进度单位折合 30 次点击。超出单次上限就截断，本轮不为同一主播拆成多次提交。
    fn like_clicks(&self) -> u64 {
        if self.done {
            return 0;
        }
        self.target
            .saturating_sub(self.current)
            .saturating_mul(30)
            .min(crate::api::MAX_MEDAL_CLICKS)
    }
}
// 三类任务独立缺省；观看任务仅展示官方进度，本地心跳不直接把它标为完成。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tasks {
    pub like: Option<Progress>,
    pub watch: Option<Progress>,
    pub danmaku: Option<Progress>,
}
/// 忽略未知类型。已支持的任务若缺少可读的进度和有效完成标记，整份详情作废，避免凭空产生待做任务。
pub fn parse_tasks(data: &Value) -> Result<Tasks> {
    let list = data["task_info"]
        .as_array()
        .context("勋章任务详情格式异常")?;
    let mut tasks = Tasks::default();
    for task in list {
        let slot = match text(&task["jump_type"]) {
            "like" => &mut tasks.like,
            "watchLive" => &mut tasks.watch,
            "sendDanmu" => &mut tasks.danmaku,
            _ => continue,
        };
        let done = flag(&task["is_done"]);
        let title = text(&task["sub_title"]);
        // 标题可能带文案、空格和其他数字，只取同一斜杠两侧紧邻的整数。
        let numbers = title.match_indices('/').find_map(|(index, _)| {
            let (left, right) = (&title[..index], &title[index + 1..]);
            let left = left
                .trim_end()
                .rsplit(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()?;
            let right = right
                .trim_start()
                .split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()?;
            Some((left, right))
        });
        ensure!(
            numbers.is_some()
                || done
                || task["is_done"] == false
                || task["is_done"] == 0
                || task["is_done"] == "0",
            "勋章任务详情格式异常：缺少有效进度及完成标记"
        );
        // 没有数字但有合法完成标记时，折成 0/1 或 1/1；false、0、"0" 也属于可用的未完成证据。
        // 有数字时，显式完成或达到目标都能阻止重复提交；任务类型重复出现时以后面的条目为准。
        let (current, target) = numbers.unwrap_or((u64::from(done), 1));
        *slot = Some(Progress {
            current,
            target,
            done: done || current >= target,
        });
    }
    Ok(tasks)
}

// 在测试线程直接计数派生 Clone 复制的勋章，不受并行测试或工作线程影响。
#[cfg(test)]
thread_local! { pub(crate) static MEDAL_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CloneProbe;
#[cfg(test)]
impl Clone for CloneProbe {
    fn clone(&self) -> Self {
        MEDAL_CLONES.set(MEDAL_CLONES.get() + 1);
        Self
    }
}

/// 一个主播的勋章及各类观测。不同 day 字段记录证据日期，防止跨日复用旧进度。
/// live、lit、free 的 None 表示未知，不能据此宣称未开播、未点亮或亲密度为零。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Medal {
    pub anchor: u64,
    pub room: u64,
    pub name: String,
    pub medal_name: String,
    pub level: u64,
    // 当前墙缺号时按主播保留。旧缓存和跳转链接可能只有短号，不能当作已核实的房间。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cached_room: Option<u64>,
    // 只证明 UID 与房号的绑定，不证明直播状态。旧快照缺省为 false。
    pub(crate) room_verified: bool,
    // 墙中的 link 可能是短号，不能当作开关播历史的规范房间号。
    #[serde(skip)]
    pub(crate) link_only_room: bool,
    pub avatar_url: String,
    pub wearing: bool,
    #[serde(skip)]
    pub room_title: String,
    // 只有本次运行的在线读数可以参与复用，不能用本地快照或最近一次重绘的时间冒充。
    #[serde(skip)]
    pub(crate) live_at: Option<Instant>,
    pub intimacy: u64,
    pub next_intimacy: u64,
    pub today_feed: u64,
    pub day_limit: u64,
    pub live: Option<u64>,
    pub lit: Option<bool>,
    pub free: Option<u64>,
    pub stream_times: crate::model::StreamTimes,
    // 今日总量的采样日、储存值的采样日、确认获得亲密度的日期、任务进度的有效日可以各不相同。
    pub wall_day: u64,
    pub free_day: u64,
    pub feed_day: u64,
    pub task_day: u64,
    // 旧缓存无法区分未完成与提交后待确认，只用来跳过已完成项。新版跨重启保留确认状态。
    pub(crate) detail_verified: bool,
    // 点赞或房间变化不抹去已查弹幕，但只允许预览；发送仍由 daily_tasks 决定是否必须复查。
    pub(crate) danmaku_preview_only: bool,
    // 成功弹幕的展示下限按日保留；官方读数独立保存，不能用本地补出的 done 作为确认或跳过复查的证据。
    pub(crate) local_danmaku_day: Option<u64>,
    pub(crate) official_danmaku: Option<Progress>,
    pub tasks: Tasks,
    pub note: String,
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) _clone_probe: CloneProbe,
}
impl Medal {
    fn offline_long_enough(&self, at: u64, threshold: u64) -> bool {
        matches!(self.live, Some(0 | 2))
            && self.stream_times.last_offline.is_some_and(|offline| {
                offline > 0
                    && self
                        .stream_times
                        .last_live
                        .is_none_or(|live| live <= offline)
                    && at.checked_sub(offline).is_some_and(|age| age >= threshold)
            })
    }

    pub(crate) fn observe_live(
        &mut self,
        room: u64,
        live: Option<u64>,
        at: Instant,
        observed: u64,
    ) -> bool {
        if self.live_at.is_some_and(|old| old >= at) {
            return false;
        }
        if room > 0 && self.task_room() == room && self.live_at.is_some() {
            self.stream_times.observe(self.live, live, observed);
        }
        let changed = self.live != live;
        self.live = live;
        self.live_at = Some(at);
        changed
    }

    // 墙中的实时值与旧墙独立采样。迟于本次响应的监控读数不能被墙响应倒退。
    fn merge_stream_times(&mut self, old: &Self, at: Instant, observed: u64) {
        if self.anchor != old.anchor {
            self.live_at = self.live.map(|_| at);
            return;
        }
        self.stream_times.merge(old.stream_times);
        if self.task_room() > 0 && self.task_room() == old.task_room() {
            if old.live_at.is_some_and(|previous| previous >= at) {
                self.live = old.live;
                self.live_at = old.live_at;
                self.room_title.clone_from(&old.room_title);
                return;
            }
            if old.live_at.is_some() {
                self.stream_times.observe(old.live, self.live, observed);
            }
        }
        self.live_at = self.live.map(|_| at);
    }
    // 未完成缺口只有当日且详情已确认时才可复用。写入开始后会撤销确认，显示数值仍可保留。
    fn daily_tasks(&self, day: u64) -> Option<&Tasks> {
        (self.task_day == day && self.detail_verified).then_some(&self.tasks)
    }

    fn invalidate_for_room_or_like(&mut self) {
        self.danmaku_preview_only |= self.detail_verified && self.tasks.danmaku.is_some();
        self.detail_verified = false;
    }

    fn confirmed_danmaku(&self, day: u64) -> Option<&Progress> {
        if self.local_danmaku_day == Some(day) {
            self.official_danmaku.as_ref()
        } else {
            self.tasks.danmaku.as_ref()
        }
    }

    fn accept_danmaku(&mut self, day: u64) {
        if self.task_day != day || self.tasks.danmaku.is_none() {
            return;
        }
        if self.local_danmaku_day != Some(day) {
            self.official_danmaku = self.tasks.danmaku.clone();
        }
        self.local_danmaku_day = Some(day);
        if let Some(task) = &mut self.tasks.danmaku {
            if task.current < task.target {
                task.current = task.current.saturating_add(1).min(task.target);
            }
            task.done = task.done || task.current >= task.target;
        }
        if self.wall_day != day {
            self.today_feed = 0;
        }
        let gain = u64::from(self.day_limit == 0 || self.today_feed < self.day_limit);
        self.today_feed = self.today_feed.saturating_add(gain);
        self.wall_day = day;
        if self.today_feed > 0 {
            self.feed_day = day;
        }
        // 等级和下级分母必须由官方提供；达到当前分母后先停在边界，不自行猜测升级。
        if self.next_intimacy == 0 || self.intimacy < self.next_intimacy {
            self.intimacy = self.intimacy.saturating_add(gain);
        }
    }

    pub(crate) fn link_room(&self) -> u64 {
        if self.room > 0 {
            self.room
        } else {
            self.cached_room.unwrap_or(0)
        }
    }

    // 在线墙提供的号码优先；缺号时只复用已核实的绑定。任务仍须单独检查最新直播状态。
    fn task_room(&self) -> u64 {
        if self.room_verified {
            self.link_room()
        } else {
            self.room
        }
    }

    fn inherit_room(&mut self, old: &Self) {
        let room = old.link_room();
        if self.anchor != old.anchor || room == 0 {
            return;
        }
        if self.link_room() == 0 {
            self.cached_room = Some(room);
        }
        if old.room_verified && self.link_room() == room {
            self.room_verified = true;
        }
    }

    // 只接受较新的监控读数；身份冲突时撤销直播状态，状态有变则清空旧标题，不替换本轮任务绑定的房间号。
    fn merge_monitor(&mut self, api: &Api) -> bool {
        let room = self.task_room();
        let Some(read) = api.recent_room(self.anchor, room) else {
            return false;
        };
        let same = self.anchor == read.anchor && (room == 0 || room == read.room);
        // 缺号墙即使更新，也没有新房间证据；不能让缓存号绕过刚发现的身份冲突。
        if self.room == 0 && !same {
            self.room_title.clear();
            return self.live.take().is_some();
        }
        if self.live_at.is_some_and(|at| at >= read.at) {
            // 房号长期有效，开播状态却有时序：墙响应晚到时只补身份，不倒退直播状态。
            if self.room == 0 && room == 0 && same {
                self.cached_room = Some(read.room);
                self.room_verified = true;
                return true;
            }
            return false;
        }
        let live = same.then_some(read.live);
        let learned_room = live.is_some() && (!self.room_verified || room == 0);
        let changed = self.live != live;
        let previous_times = self.stream_times;
        if changed {
            self.room_title.clear();
        }
        self.observe_live(
            read.room,
            live,
            read.at,
            now().saturating_sub(read.at.elapsed().as_secs()),
        );
        // 首次匹配后保存监控已核实的规范房间号。未知旧号不参与本次开关播时间推算。
        if learned_room {
            if self.room == 0 {
                self.cached_room = Some(read.room);
            }
            self.room_verified = true;
        }
        changed || learned_room || previous_times != self.stream_times
    }

    pub fn light_label(&self) -> &'static str {
        match self.lit {
            Some(true) if self.free.unwrap_or(0) > 0 => "点亮·无法升级",
            Some(true) => "已点亮",
            Some(false) => "未点亮",
            None => "点亮待查",
        }
    }
    /// 仅接受当天墙数据的正向值或当天详情观测证据，不把旧日数值当成今日获得。
    pub fn got_feed_today(&self, day: u64) -> bool {
        self.feed_day == day || self.wall_day == day && self.today_feed > 0
    }
    // 详情可能只含任务，也可能同时返回奖励。升级时新等级的分子可以比旧等级小。
    fn merge_rewards(&mut self, data: &Value, day: u64) {
        let field =
            |key: &str| optional_num(&data["medal_info"][key]).or_else(|| optional_num(&data[key]));
        if let Some(feed) = field("today_feed") {
            self.today_feed = if self.wall_day == day {
                self.today_feed.max(feed)
            } else {
                feed
            };
            self.wall_day = day;
            if feed > 0 {
                self.feed_day = day;
            }
        }
        if let Some(limit) = field("day_limit").filter(|&n| n > 0) {
            self.day_limit = limit;
        }
        let level = field("level").filter(|&n| n > 0).unwrap_or(self.level);
        let current = field("intimacy");
        let target = field("next_intimacy");
        if level > self.level {
            // 不把旧等级的进度拼到新等级上，缺字段时等勋章墙补齐。
            if let (Some(current), Some(target)) = (current, target) {
                self.level = level;
                self.intimacy = current;
                self.next_intimacy = target;
            }
        } else if level == self.level {
            if let Some(current) = current {
                self.intimacy = self.intimacy.max(current);
            }
            if let Some(target) = target.filter(|&n| n > 0) {
                self.next_intimacy = target;
            }
        }
    }
    pub fn apply_detail(&mut self, data: &Value, day: u64) -> Result<Tasks> {
        // 任务解析成功才合并详情。首次读到的储存值可能来自昨天，只有同日两次采样的增量才能证明今天有新增。
        let tasks = parse_tasks(data)?;
        if let Some(free) = optional_num(&data["free_intimacy"]) {
            if self.free_day == day && self.free.is_some_and(|old| free > old) {
                self.feed_day = day;
            }
            self.free = Some(free);
            self.free_day = day;
        }
        self.merge_rewards(data, day);
        // 详情未提供点亮字段时保留旧观测；显式零值则可以将已点亮更新为未点亮。
        if !data["light_source"].is_null() || !data["is_lighted"].is_null() {
            self.lit = Some(num(&data["light_source"]) > 0 || flag(&data["is_lighted"]));
        }
        let mut displayed = tasks.clone();
        if self.local_danmaku_day == Some(day) && self.task_day == day {
            if let Some(old) = &self.tasks.danmaku {
                if let Some(task) = &mut displayed.danmaku {
                    task.current = task.current.max(old.current.min(task.target));
                    task.done = task.done || task.current >= task.target;
                } else {
                    displayed.danmaku = Some(old.clone());
                }
            }
        } else {
            self.local_danmaku_day = None;
        }
        self.official_danmaku = tasks.danmaku.clone();
        self.tasks = displayed;
        self.task_day = day;
        self.detail_verified = true;
        self.danmaku_preview_only = false;
        // 调用者用原始官方进度计算缺口和确认；展示下限只用于界面与限制重复发送。
        Ok(tasks)
    }
}
/// 主播 UID 是稳定去重身份；房间号可从官方链接补取，未知直播状态保持 None。
pub fn parse_wall(data: &Value, day: u64) -> Result<Vec<Medal>> {
    let list = data["list"].as_array().context("勋章墙接口返回格式异常")?;
    ensure!(list.len() <= 5000, "勋章墙超过5000项限制");
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(list.len());
    for item in list {
        ensure!(item.is_object(), "勋章墙存在无效条目");
        let info = &item["medal_info"];
        let anchor = optional_num(&info["target_id"])
            .or_else(|| optional_num(&item["target_id"]))
            .unwrap_or(0);
        ensure!(anchor > 0, "勋章墙条目缺少主播UID");
        // 同一主播多次出现只采首项，不把重复条目的房间号、任务或昵称拼成一个新身份。
        if !seen.insert(anchor) {
            continue;
        }
        let link = text(&item["link"]);
        let canonical = optional_num(&item["room_id"]).filter(|n| *n > 0);
        let room = canonical
            .or_else(|| {
                link.strip_prefix("//live.bilibili.com/").map_or_else(
                    || room_id(link),
                    |tail| room_id(&format!("https://live.bilibili.com/{tail}")),
                )
            })
            .unwrap_or(0);
        result.push(Medal {
            anchor,
            room,
            room_verified: canonical.is_some(),
            link_only_room: canonical.is_none() && room != 0,
            wearing: flag(&info["wearing_status"]),
            room_title: ["room_title", "live_title", "title"]
                .into_iter()
                .map(|key| text(&item[key]).trim())
                .find(|title| !title.is_empty())
                .unwrap_or_default()
                .chars()
                .take(160)
                .collect(),
            name: text(&item["target_name"]).chars().take(100).collect(),
            avatar_url: text(&item["target_icon"]).chars().take(2048).collect(),
            medal_name: text(&info["medal_name"]).chars().take(50).collect(),
            level: num(&info["level"]),
            intimacy: num(&info["intimacy"]),
            next_intimacy: num(&info["next_intimacy"]),
            today_feed: num(&info["today_feed"]),
            day_limit: num(&info["day_limit"]),
            live: optional_num(&item["live_status"]).filter(|n| *n <= 2),
            lit: item["uinfo_medal"]
                .get("is_light")
                .filter(|v| !v.is_null())
                .map(flag),
            wall_day: day,
            feed_day: if num(&info["today_feed"]) > 0 { day } else { 0 },
            ..Default::default()
        });
    }
    Ok(result)
}

/// 分类和搜索可用于限定下一次手动任务，不改变勾选、已保存名单或已启动的批次。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    #[default]
    All,
    Selected,
    Live,
    NoFeed,
    Lit,
}
impl Filter {
    pub const ALL: [(Self, &'static str); 5] = [
        (Self::All, "全部"),
        (Self::Selected, "已选择"),
        (Self::Live, "直播中"),
        (Self::NoFeed, "今日未获取"),
        (Self::Lit, "已点亮"),
    ];
    // “今日未获取”包含尚无正向证据的未知项，并不宣称它们在服务端的获得量一定为零。
    pub fn matches(self, medal: &Medal, selected: &BTreeSet<u64>, day: u64) -> bool {
        match self {
            Self::All => true,
            Self::Selected => selected.contains(&medal.anchor),
            Self::Live => medal.live == Some(1),
            Self::NoFeed => !medal.got_feed_today(day),
            Self::Lit => medal.lit == Some(true),
        }
    }
}
/// 队列进度按主播计，未入队的主播另列。一位主播可能发送多条弹幕，写入次数需单独统计。
/// sent 包括结果未知的尝试。accepted 表示接口接受，confirmed 则按后续详情确认完成的主播计数。
#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    pub done: usize,
    pub total: usize,
    pub ok: usize,
    pub skipped: usize,
    pub failed: usize,
    pub sent: usize,
    pub accepted: usize,
    pub rejected: usize,
    pub confirmed: usize,
    pub missing_room: usize,
    pub missing_task: usize,
    pub already_done: usize,
    pub write_kind: &'static str,
}
impl Stats {
    fn batch_progress(&self, excluded: usize) -> String {
        format!(
            "{}/{} 位 · 处理成功 {} / 跳过 {} / 异常 {} · 未入队 {excluded}",
            self.done, self.total, self.ok, self.skipped, self.failed
        )
    }
    pub fn summary(&self) -> String {
        if self.write_kind.is_empty() {
            return String::new();
        }
        let unit = if self.write_kind == "弹幕" {
            "条"
        } else {
            "次"
        };
        format!("{}尝试 {}{unit} · 已接受 {}{unit} · 已拒绝 {}{unit} · 结果未知 {}{unit} · 提交后确认完成 {} 位 · 原已完成 {} 位 · 无对应任务 {} 位 · 缺房间号 {} 位",
            self.write_kind, self.sent, self.accepted, self.rejected, self.sent.saturating_sub(self.accepted + self.rejected),
            self.confirmed, self.already_done, self.missing_task, self.missing_room)
    }
}

static NEXT_TASK_BATCH_ID: AtomicU64 = AtomicU64::new(1);

fn task_kind(action: &Action) -> Option<TaskKind> {
    match action {
        Action::Like | Action::LikeSaved | Action::AutoLike => Some(TaskKind::Like),
        Action::Danmaku(_) | Action::AutoDanmaku(_) => Some(TaskKind::Danmaku),
        _ => None,
    }
}

fn task_title(action: &Action) -> String {
    action.title().to_owned()
}
// 不预读网络；本地接受过写入的展示值不能作为新的官方计划证据。
fn cached_danmaku_budget(row: &Medal, day: u64) -> Option<u64> {
    if row.room == 0 || row.local_danmaku_day == Some(day) {
        return None;
    }
    let tasks = row.daily_tasks(day)?;
    let missing = tasks.danmaku.as_ref().map_or(0, |p| {
        if p.done {
            0
        } else {
            p.target.saturating_sub(p.current)
        }
    });
    (missing <= MAX_DANMAKU_PER_HOST).then_some(missing)
}

fn danmaku_plan(queue: &[Medal], day: u64) -> (u64, usize) {
    let (mut known, mut pending) = (0, 0);
    for row in queue {
        match cached_danmaku_budget(row, day) {
            Some(lines) => known += lines,
            None => pending += 1,
        }
    }
    (known, pending)
}

fn publish_danmaku_plan(task: &mut TaskProgress, (known, pending): (u64, usize)) {
    task.total = (pending == 0).then_some(known);
    task.partial_plan = (pending > 0).then_some((known, pending));
}
fn task_finish_phase(
    outcome_ok: bool,
    stopped: bool,
    remaining_cooldown: u64,
    done: usize,
    total: usize,
) -> TaskPhase {
    if stopped {
        TaskPhase::Stopped
    } else if !outcome_ok {
        TaskPhase::Failed
    } else if remaining_cooldown > 0 && done < total {
        TaskPhase::Stopped
    } else {
        TaskPhase::Completed
    }
}
/// 仅内存中的批次墙钟时间，暂停也计入；UI 采样不发布版本或触发持久化。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BatchTimer {
    started: Option<Instant>,
    seconds: Option<u64>,
}
impl BatchTimer {
    pub(crate) fn start(&mut self, at: Instant) {
        self.started = Some(at);
        self.seconds = Some(0);
    }
    fn start_if_idle(&mut self, at: Instant) {
        if self.started.is_none() {
            self.start(at);
        }
    }
    pub(crate) fn sample(self, at: Instant) -> Self {
        Self {
            seconds: self
                .started
                .map(|start| at.saturating_duration_since(start).as_secs())
                .or(self.seconds),
            ..self
        }
    }
    pub(crate) fn finish(&mut self, at: Instant) {
        *self = self.sample(at);
        self.started = None;
    }
}

/// 当前账号的墙数据、选择草稿及任务运行状态；账号切换时选择与缓存均隔离。
#[derive(Clone, Debug)]
pub struct MedalState {
    pub uid: u64,
    pub account: String,
    pub medals: Vec<Medal>,
    pub selected: BTreeSet<u64>,
    // None 表示从未保存，Some(空集合) 表示用户明确保存了空选择。后台写盘不提交草稿。
    pub saved_selection: Option<Arc<BTreeSet<u64>>>,
    pub last_message: String,
    pub refreshed_at: u64,
    // cached_at 标记当前展示的是本地墙。只有本次运行收到在线墙才设置 refreshed_at，空墙也算成功。
    pub cached_at: Option<u64>,
    pub sync_details: bool,
    pub auto_like: bool,
    /// Per-account automatic danmaku policy. Disabled in legacy caches by serde defaults.
    pub auto_danmaku_enabled: bool,
    pub auto_danmaku_offline_seconds: u64,
    /// 每主播、每北京时间日只允许一轮自动尝试；在首条 POST 前持久化。
    pub auto_danmaku_attempt_day: u64,
    pub auto_danmaku_attempted: BTreeSet<u64>,
    pub(crate) auto_danmaku_checked_day: u64,
    pub(crate) auto_danmaku_next: Option<u64>,
    // 按主播记录开播；执行时另行核对房间绑定、直播状态和当天进度。
    pub(crate) auto_like_pending: BTreeSet<u64>,
    // 线上墙可用不代表本地偏好已读出。旧快照也要保留此标记，禁止延迟写回默认值。
    pub(crate) cache_read_failed: bool,
    // 缓存或在线墙就绪时唤醒页面。多次通知可以合并，界面按版本号读取最新快照。
    pub(crate) wall_ready: Arc<tokio::sync::Notify>,
    // revision 用于界面操作的完整校验；rows_revision 变化才触发行比较与差量同步，不要求复制整墙。
    pub(crate) rows_revision: u64,
    // 持久化内容的基线发生变化时推进，表示需要落盘的状态版本，并不保证此时已经写盘成功。
    // merge_monitor 只更新实时观测，不推进此基线，避免让在途偏好保存失效。
    pub(crate) durable_revision: u64,
    pub(crate) batch_timer: BatchTimer,
    pub status: String,
    pub running: bool,
    pub paused: bool,
    pub stats: Stats,
    pub revision: u64,
    /// 当前用户可见任务；刷新/进度查询等只读批次保持 None，避免后台弹出误导性提醒。
    pub(crate) task: Option<TaskProgress>,
}
impl Default for MedalState {
    fn default() -> Self {
        Self {
            uid: 0,
            account: String::new(),
            medals: vec![],
            selected: BTreeSet::new(),
            saved_selection: None,
            last_message: String::new(),
            refreshed_at: 0,
            cached_at: None,
            sync_details: false,
            auto_like: false,
            auto_danmaku_enabled: false,
            auto_danmaku_offline_seconds: 3600,
            auto_danmaku_attempt_day: 0,
            auto_danmaku_attempted: BTreeSet::new(),
            auto_danmaku_checked_day: 0,
            auto_danmaku_next: None,
            auto_like_pending: BTreeSet::new(),
            cache_read_failed: false,
            wall_ready: Default::default(),
            status: "请先在“账号与数据”保存账号".into(),
            running: false,
            paused: false,
            stats: Stats::default(),
            batch_timer: BatchTimer::default(),
            revision: 0,
            rows_revision: 0,
            durable_revision: 0,
            task: None,
        }
    }
}

impl MedalState {
    /// 仅复制通知所需的轻量字段，不复制勋章墙或头像地址。
    pub(crate) fn task_progress(&self) -> Option<TaskProgress> {
        self.task.clone()
    }

    fn begin_task(&mut self, action: &Action) {
        let Some(kind) = task_kind(action) else {
            return;
        };
        self.task = Some(TaskProgress {
            batch_id: NEXT_TASK_BATCH_ID.fetch_add(1, Ordering::Relaxed),
            kind,
            phase: TaskPhase::Preparing,
            done: 0,
            total: None,
            partial_plan: None,
            title: task_title(action),
            status: self.status.chars().take(240).collect(),
        });
    }

    fn sync_task(&mut self, phase: Option<TaskPhase>) {
        let Some(task) = &mut self.task else {
            return;
        };
        if let Some(phase) = phase {
            task.phase = phase;
        }
        if task.kind == TaskKind::Danmaku {
            task.done = self.stats.sent as u64;
        } else {
            task.done = self.stats.done as u64;
            task.total = (!self.stats.write_kind.is_empty()).then_some(self.stats.total as u64);
        }
        task.status = self.status.chars().take(240).collect();
    }

    pub(crate) fn set_task_phase(&mut self, phase: TaskPhase) {
        self.sync_task(Some(phase));
    }

    pub(crate) fn status_text(&self) -> String {
        match self.batch_timer.sample(Instant::now()).seconds {
            Some(seconds) => format!("{} · 已耗时 {seconds} 秒", self.status),
            None => self.status.clone(),
        }
    }

    // 行数据、持久化观测或偏好更新共用入口；单纯进度文本和选择草稿只需推进完整版本。
    pub(crate) fn rows_changed(&mut self) {
        self.revision += 1;
        self.rows_revision = self.revision;
        self.durable_revision += 1;
    }

    pub fn auto_like_enabled(&self) -> bool {
        self.auto_like
            && self
                .saved_selection
                .as_ref()
                .is_some_and(|ids| !ids.is_empty())
    }
    /// 墙按主播 UID 去重，计数相等才说明当天的完成记录覆盖整个保存名单。
    pub fn auto_like_due(&self, day: u64) -> bool {
        let Some(saved) = self.saved_selection.as_deref() else {
            return false;
        };
        self.auto_like
            && !saved.is_empty()
            && self
                .medals
                .iter()
                .filter(|medal| {
                    Action::LikeSaved.completed(medal, day) && saved.contains(&medal.anchor)
                })
                .count()
                < saved.len()
    }

    pub(crate) fn take_auto_likes(&mut self, day: u64) -> BTreeSet<u64> {
        let pending = std::mem::take(&mut self.auto_like_pending);
        if pending.is_empty() {
            return pending;
        }
        if let Some(saved) = self.saved_selection.as_deref().filter(|_| self.auto_like) {
            self.medals
                .iter()
                .filter(|row| {
                    pending.contains(&row.anchor)
                        && saved.contains(&row.anchor)
                        && row.live == Some(1)
                        && !Action::AutoLike.completed(row, day)
                })
                .map(|row| row.anchor)
                .collect()
        } else {
            BTreeSet::new()
        }
    }

    pub(crate) fn danmaku_due(&self, day: u64, now: u64) -> bool {
        self.auto_danmaku_enabled && (self.auto_danmaku_checked_day != day
            || self.auto_danmaku_next.is_some_and(|at| now >= at))
    }

    /// 一次扫描同时计算本批和下一次到期时间；未知进度只交给工作线程复核。
    pub(crate) fn auto_danmaku_plan(&mut self, day: u64, now: u64) -> Option<(String, BTreeSet<u64>)> {
        self.auto_danmaku_checked_day = day;
        self.auto_danmaku_next = None;
        if !self.auto_danmaku_enabled
            || self.uid == 0
            || self.auto_danmaku_attempt_day > day
            || validate_message(&self.last_message).is_err()
        {
            return None;
        }
        let saved = self.saved_selection.as_deref()?;
        let threshold = self.auto_danmaku_offline_seconds.max(60);
        let mut candidates = BTreeSet::new();
        for row in &self.medals {
            if !saved.contains(&row.anchor)
                || (self.auto_danmaku_attempt_day == day && self.auto_danmaku_attempted.contains(&row.anchor))
                || row.local_danmaku_day == Some(day)
                || (row.task_day == day && row.confirmed_danmaku(day)
                    .is_some_and(|task| task.done || task.current >= task.target))
                || !row.offline_long_enough(now, 0)
            { continue; }
            let Some(at) = row.stream_times.last_offline.and_then(|t| t.checked_add(threshold)) else { continue; };
            if at <= now {
                candidates.insert(row.anchor);
            } else {
                self.auto_danmaku_next = Some(self.auto_danmaku_next.map_or(at, |old| old.min(at)));
            }
        }
        if candidates.is_empty() {
            return None;
        }
        Some((self.last_message.clone(), candidates))
    }

    /// 短时间内切页复用已成功获取的墙。跨北京时间零点或系统时钟回拨后重新核对。
    pub fn needs_refresh(&self, time: u64) -> bool {
        self.refreshed_at == 0
            || beijing_day(self.refreshed_at) != beijing_day(time)
            || time
                .checked_sub(self.refreshed_at)
                .is_none_or(|age| age >= 300)
    }

    pub(crate) fn merge_monitor(&mut self, api: &Api) -> bool {
        if self.refreshed_at == 0 || api.expired() {
            return false;
        }
        let mut changed = false;
        let mut observations_changed = false;
        let day = beijing_day(now());
        let saved = self.saved_selection.as_deref().filter(|_| self.auto_like);
        for medal in &mut self.medals {
            let old_live = medal.live;
            let old_room = medal.task_room();
            let was_verified = medal.room_verified;
            let previous_times = medal.stream_times;
            let row_changed = medal.merge_monitor(api);
            // 先看到开播、随后才核实房间号时也只入队一次。
            if (old_live != Some(1) || old_room == 0)
                && medal.live == Some(1)
                && medal.task_room() != 0
                && saved.is_some_and(|ids| ids.contains(&medal.anchor))
                && !Action::AutoLike.completed(medal, day)
            {
                self.auto_like_pending.insert(medal.anchor);
            }
            changed |= row_changed;
            if previous_times.last_offline != medal.stream_times.last_offline
                && self.saved_selection.as_ref().is_some_and(|ids| ids.contains(&medal.anchor)) {
                self.auto_danmaku_checked_day = 0;
            }
            observations_changed |=
                previous_times != medal.stream_times || was_verified != medal.room_verified;
        }
        if changed {
            // live/live_at 在恢复时不能用作在线证据；live 虽会随快照序列化，读缓存时仍会撤销。
            // 此处只推进展示与任务版本，保留保存基线版本，不覆盖并行保存期间的新实时读数。
            self.revision += 1;
            self.rows_revision = self.revision;
        }
        // 面板会安排后台写快照：既保留开播/下播观测，也持久化本次核实的规范房间号。
        observations_changed
    }

    /// 使任务日期失效后，旧进度不再参与展示或跳过判断。今日获取量与勾选名单仍保留。
    pub(crate) fn clear_observations(&mut self) {
        for row in &mut self.medals {
            row.free = None;
            row.free_day = 0;
            row.feed_day = 0;
            row.task_day = 0;
            row.danmaku_preview_only = false;
            row.local_danmaku_day = None;
            row.official_danmaku = None;
            row.note.clear();
        }
    }

    // 自动点赞仅可用工作台一分钟内的同主播、同房间开播观测代替过期的整墙状态。
    // 不续期整墙；跨日、回拨、重启后尚未加载在线墙时仍须刷新。
    fn like_status_fresh(&self, api: &Api, anchor: u64, room: u64, auto: bool) -> bool {
        let time = now();
        !self.needs_refresh(time)
            || (auto
                && self.refreshed_at > 0
                && self.refreshed_at <= time
                && beijing_day(self.refreshed_at) == beijing_day(time)
                && !self.cache_read_failed
                && api.recent_room(anchor, room).is_some_and(|read| {
                    read.anchor == anchor && read.room == room && read.live == 1
                }))
    }

    fn reuse_wall(
        &mut self,
        api: &Api,
        uid: u64,
        selected: &BTreeSet<u64>,
        action: &Action,
    ) -> bool {
        let auto_like = matches!(action, Action::AutoLike);
        if self.uid != uid
            || self.refreshed_at == 0
            || (!auto_like && self.needs_refresh(now()))
            || self.cache_read_failed
            || selected.is_empty()
        {
            return false;
        }
        self.merge_monitor(api);
        let known = self
            .medals
            .iter()
            .filter(|m| selected.contains(&m.anchor))
            .filter(|m| {
                let room = if action.is_like() {
                    m.task_room()
                } else {
                    m.room
                };
                room > 0
                    && m.live.is_some()
                    && m.live_at
                        .is_some_and(|at| at.elapsed() < crate::api::READ_TTL)
                    && (!auto_like || self.like_status_fresh(api, m.anchor, room, true))
            })
            .count();
        known == selected.len()
    }

    fn clear_account(&mut self) {
        self.uid = 0;
        self.account.clear();
        self.medals.clear();
        self.selected.clear();
        self.saved_selection = None;
        self.sync_details = false;
        self.auto_like = false;
        self.auto_danmaku_enabled = false;
        self.auto_danmaku_offline_seconds = 3600;
        self.auto_danmaku_attempt_day = 0;
        self.auto_danmaku_attempted.clear();
        self.auto_danmaku_checked_day = 0;
        self.auto_danmaku_next = None;
        self.auto_like_pending.clear();
        self.last_message.clear();
        self.refreshed_at = 0;
        self.cached_at = None;
        self.cache_read_failed = false;
        self.rows_changed();
    }
}

// selection_saved 区分“从未保存”和“明确保存空名单”，避免重启后自动选中直播主播。
#[derive(Deserialize, Serialize)]
struct Cache {
    uid: u64,
    medals: Vec<Medal>,
    selected: BTreeSet<u64>,
    selection_saved: bool,
    last_message: String,
    #[serde(default)]
    sync_details: bool,
    #[serde(default)]
    auto_like: bool,
    #[serde(default)]
    auto_danmaku_enabled: bool,
    #[serde(default = "default_auto_danmaku_offline_seconds")]
    auto_danmaku_offline_seconds: u64,
    #[serde(default)]
    auto_danmaku_attempt_day: u64,
    #[serde(default)]
    auto_danmaku_attempted: BTreeSet<u64>,
    #[serde(default)]
    refreshed_at: u64,
}
fn default_auto_danmaku_offline_seconds() -> u64 {
    3600
}
fn cache_path(dir: &Path, uid: u64) -> PathBuf {
    dir.join(format!("medals-{uid}.json"))
}
#[derive(Debug)]
struct CorruptLegacyJson;
impl std::fmt::Display for CorruptLegacyJson {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("旧勋章缓存 JSON 已损坏")
    }
}
// 优先读取数据库。只有没有对应记录才尝试旧文件，校验账号、数量和主播身份后再迁入数据库。
fn load_cache(dir: &Path, uid: u64) -> Result<Option<Cache>> {
    let stored = crate::database::medal(dir, uid)?;
    let legacy = stored.is_none();
    let data = match stored {
        Some(data) => data,
        None => match store::read_limited(&cache_path(dir, uid), 8 * 1024 * 1024)? {
            Some(bytes) => bytes,
            None => return Ok(None),
        },
    };
    ensure!(data.len() <= 8 * 1024 * 1024, "勋章缓存超过8MiB限制");
    let mut cache: Cache = serde_json::from_slice(&data).map_err(|error| {
        // 仅对已读完且语法损坏的旧文件允许重建。数据库记录、未知格式和读取失败均保留原值。
        if legacy && (error.is_syntax() || error.is_eof()) {
            anyhow::Error::msg(CorruptLegacyJson)
        } else {
            anyhow::anyhow!("勋章缓存格式无效")
        }
    })?;
    ensure!(
        uid > 0 && cache.uid == uid && cache.medals.len() <= 5000,
        "勋章缓存账号或数量异常"
    );
    let mut anchors = HashSet::with_capacity(cache.medals.len());
    let times = crate::database::stream_times(
        dir,
        &cache
            .medals
            .iter()
            .map(|row| row.anchor)
            .collect::<Vec<_>>(),
    )?;
    for medal in &mut cache.medals {
        ensure!(
            medal.anchor > 0 && anchors.insert(medal.anchor),
            "勋章缓存主播无效或重复"
        );
        // 缓存中的直播状态和上轮操作提示都具有时效性；任务日期与完成记录保留，供同日安全跳过。
        medal.live = None;
        if let Some(times) = times.get(&medal.anchor) {
            medal.stream_times.merge(*times);
        }
        medal.note.clear();
    }
    cache
        .selected
        .retain(|anchor| cache.selection_saved && anchors.contains(anchor));
    if legacy {
        crate::database::save_medal(dir, uid, &serde_json::to_vec(&cache)?, None)?;
    }
    Ok(Some(cache))
}
/// 按登录账号保存墙、已提交的选择及偏好。恢复后可据此判断是否需要进页点赞，写入目标仍须从线上核实。
pub fn save_cache(state: &MedalState) -> Result<()> {
    save_cache_to(state, &store::dir())
}
pub(crate) fn save_cache_to(state: &MedalState, dir: &Path) -> Result<()> {
    save_batch(state, dir, None)
}
fn save_batch(state: &MedalState, dir: &Path, action: Option<&str>) -> Result<()> {
    ensure!(
        state.uid > 0 && state.refreshed_at > 0,
        "请先加载账号的勋章墙"
    );
    ensure!(
        !state.cache_read_failed,
        "本地勋章设置读取失败，请刷新勋章墙后重试"
    );
    // 工作线程持锁复制快照，释放锁后再进入这里。序列化借用快照及已保存名单，避免再次复制整墙或带入勾选草稿。
    #[derive(Serialize)]
    struct CacheRef<'a> {
        uid: u64,
        medals: &'a [Medal],
        selected: &'a BTreeSet<u64>,
        selection_saved: bool,
        last_message: &'a str,
        refreshed_at: u64,
        sync_details: bool,
        auto_like: bool,
        auto_danmaku_enabled: bool,
        auto_danmaku_offline_seconds: u64,
        auto_danmaku_attempt_day: u64,
        auto_danmaku_attempted: &'a BTreeSet<u64>,
    }
    let empty = BTreeSet::new();
    let cache = CacheRef {
        uid: state.uid,
        medals: &state.medals,
        sync_details: state.sync_details,
        auto_like: state.auto_like_enabled(),
        selected: state.saved_selection.as_deref().unwrap_or(&empty),
        selection_saved: state.saved_selection.is_some(),
        last_message: &state.last_message,
        refreshed_at: state.refreshed_at,
        auto_danmaku_enabled: state.auto_danmaku_enabled,
        auto_danmaku_offline_seconds: state.auto_danmaku_offline_seconds,
        auto_danmaku_attempt_day: state.auto_danmaku_attempt_day,
        auto_danmaku_attempted: &state.auto_danmaku_attempted,
    };
    let data = serde_json::to_vec(&cache)?;
    ensure!(data.len() <= 8 * 1024 * 1024, "勋章缓存超过8MiB限制");
    let batch = if let Some(action) = action {
        Some((action, serde_json::to_string(&state.stats)?))
    } else {
        None
    };
    let times = state
        .medals
        .iter()
        .map(|row| (row.anchor, row.stream_times))
        .collect::<Vec<_>>();
    crate::database::save_medal_observations(dir, state.uid, &data, batch, &times)
}

/// 手动任务只接收界面本次核对的 UID，绝不临时替换整墙的勾选草稿。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TaskTargets {
    uid: u64,
    revision: u64,
    day: u64,
    pub(crate) anchors: BTreeSet<u64>,
}

impl TaskTargets {
    pub(crate) fn new(view: &MedalState, day: u64, anchors: BTreeSet<u64>) -> Self {
        Self {
            uid: view.uid,
            revision: view.revision,
            day,
            anchors,
        }
    }

    fn check(&self, state: &MedalState, day: u64) -> Result<()> {
        self.check_scope(state, day, &state.selected)
    }

    fn check_scope(&self, state: &MedalState, day: u64, scope: &BTreeSet<u64>) -> Result<()> {
        // 必须在发布 running 的同一临界区调用；筛选后的名单只能是当前勾选的非空子集。
        ensure!(state.uid > 0 && state.refreshed_at > 0, "请先刷新勋章墙");
        ensure!(
            self.uid == state.uid
                && self.revision == state.revision
                && self.day == day
                && self.anchors.is_subset(scope),
            "勋章墙、日期或选择已变化，请重新核对任务范围"
        );
        ensure!(!self.anchors.is_empty(), "请先在任务范围内勾选主播");
        Ok(())
    }
}

/// 每次启动只执行一轮。进页可按偏好转为快捷点赞，手动刷新始终只读。
#[derive(Clone)]
pub enum Action {
    Enter,
    Refresh,
    Progress,
    Like,
    LikeSaved,
    AutoLike,
    Danmaku(String),
    AutoDanmaku(String),
}
impl Action {
    fn is_like(&self) -> bool {
        matches!(self, Self::Like | Self::LikeSaved | Self::AutoLike)
    }
    pub(crate) fn is_automatic(&self) -> bool {
        matches!(self, Self::AutoLike | Self::AutoDanmaku(_))
    }
    fn completed(&self, row: &Medal, day: u64) -> bool {
        // 完成记录只用于阻止重复提交，旧缓存即使没有详情确认标记也能跳过；不能反向授权未完成写入。
        if row.task_day != day {
            return false;
        }
        match self {
            Self::Like | Self::LikeSaved | Self::AutoLike => row.tasks.like.as_ref(),
            Self::Danmaku(_) | Self::AutoDanmaku(_) => row.confirmed_danmaku(day),
            _ => None,
        }
        .is_some_and(|task| task.done || task.current >= task.target)
    }
    pub fn is_refresh(&self) -> bool {
        matches!(self, Self::Refresh | Self::Enter)
    }
    pub fn title(&self) -> &'static str {
        match self {
            Self::Enter => "打开勋章墙",
            Self::Refresh => "刷新勋章墙",
            Self::Progress => "获取任务进度",
            Self::Like => "批量点赞",
            Self::LikeSaved => "快捷点赞",
            Self::AutoLike => "开播自动点赞",
            Self::Danmaku(_) => "发送任务弹幕",
            Self::AutoDanmaku(_) => "自动发送下播任务弹幕",
        }
    }
}
pub fn validate_message(message: &str) -> Result<()> {
    // 按 Unicode 字符计数而非 UTF-8 字节计数；这里只校验，预览入口另负责修剪首尾空白。
    ensure!(!message.trim().is_empty(), "请输入弹幕内容");
    ensure!(
        message.chars().count() <= 20 && !message.chars().any(char::is_control),
        "弹幕限20字，不能含换行或控制字符"
    );
    Ok(())
}

/// 每次启动分配独立的内存日志。工作线程、面板和已打开的弹窗共享同一批次，
/// 不从全局历史按时间或文案反推归属，也不随整墙快照复制或落盘。
#[derive(Clone, Default)]
pub(crate) struct BatchLog(Arc<Mutex<BatchLines>>);

#[derive(Default)]
struct BatchLines {
    first: usize,
    lines: VecDeque<Box<str>>,
}

impl BatchLog {
    pub(crate) fn push(&self, message: &str) {
        let mut line = format!("[{}] {message}", crate::model::local_time());
        crate::log_archive::redact(&mut line);
        if line.len() > 1024 {
            line.truncate(line.floor_char_boundary(1024));
            line.push('…');
        }
        let mut log = self.0.lock().unwrap();
        if log.lines.len() == crate::logging::MAX_LOG_LIMIT {
            log.lines.pop_front();
            log.first += 1;
        }
        log.lines.push_back(line.into_boxed_str());
    }

    // 使用批次内不变的序号，绘制期间即使新增或淘汰旧行也不会读到别的记录。
    pub(crate) fn range(&self) -> std::ops::Range<usize> {
        let log = self.0.lock().unwrap();
        log.first..log.first + log.lines.len()
    }

    pub(crate) fn line(&self, id: usize) -> Option<String> {
        let log = self.0.lock().unwrap();
        log.lines
            .get(id.checked_sub(log.first)?)
            .map(|line| line.to_string())
    }
}

/// 独立于抽奖监控的工作句柄，暂停可恢复，停止结束本轮；析构时等待线程收尾。
pub struct MedalRunner {
    pub(crate) batch_log: BatchLog,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    pause_epoch: Arc<AtomicU64>,
    thread: Option<std::thread::JoinHandle<()>>,
    wake: Arc<tokio::sync::Notify>,
}
impl MedalRunner {
    pub(crate) fn start(
        api: Api,
        state: SharedMedals,
        logs: Shared,
        action: Action,
        targets: Option<TaskTargets>,
    ) -> Result<Self> {
        Self::start_batch(api, state, logs, action, targets, store::dir())
    }
    #[cfg(test)]
    fn start_in(
        api: Api,
        state: SharedMedals,
        logs: Shared,
        action: Action,
        cache_dir: PathBuf,
    ) -> Result<Self> {
        let targets = matches!(
            action,
            Action::Progress | Action::Like | Action::AutoLike | Action::AutoDanmaku(_)
        )
        .then(|| {
            let view = state.lock().unwrap();
            TaskTargets::new(&view, beijing_day(now()), view.selected.clone())
        });
        Self::start_batch(api, state, logs, action, targets, cache_dir)
    }
    fn start_batch(
        api: Api,
        state: SharedMedals,
        logs: Shared,
        action: Action,
        targets: Option<TaskTargets>,
        cache_dir: PathBuf,
    ) -> Result<Self> {
        if let Action::Danmaku(message) | Action::AutoDanmaku(message) = &action {
            validate_message(message)?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let pause_epoch = Arc::new(AtomicU64::new(0));
        let write_pause = paused.clone();
        let batch_day = beijing_day(now());
        // 日期和暂停由整批共用，点赞的实时状态在绑定主播、房间后由 like 的写守卫复核。
        let api = api
            .for_medals(stop.clone())?
            .with_logs(logs.clone())
            .with_pause(paused.clone())
            .with_write_guard(Arc::new(move || {
                ensure!(
                    !write_pause.load(Ordering::Relaxed),
                    "勋章任务已暂停，未发送请求"
                );
                ensure!(
                    beijing_day(now()) == batch_day,
                    "勋章任务已跨日，取消未发送请求"
                );
                Ok(())
            }));
        let wake = Arc::new(tokio::sync::Notify::new());
        let batch_log = BatchLog::default();
        let mut worker = Worker {
            batch_log: batch_log.clone(),
            api,
            state: state.clone(),
            logs,
            stop: stop.clone(),
            paused: paused.clone(),
            wake: wake.clone(),
            pause_epoch: pause_epoch.clone(),
            day: batch_day,
            cache_dir,
            #[cfg(test)]
            _test_cache: None,
            #[cfg(test)]
            fast_steps: false,
        };
        let (uid, selected) = {
            let mut state = state.lock().unwrap();
            // 在同一把锁内核对本次名单并发布运行状态。冷启动的刷新、快捷点赞仍由登录后读取的偏好决定。
            ensure!(!state.running, "已有勋章任务正在执行");
            let selected = match (&action, targets) {
                (Action::Enter | Action::Refresh | Action::LikeSaved, None) => BTreeSet::new(),
                (action, Some(targets)) if action.is_automatic() => {
                    let saved = state
                        .saved_selection
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("没有已保存的主播名单"))?;
                    targets.check_scope(&state, batch_day, saved)?;
                    targets.anchors
                }
                (Action::Progress | Action::Like | Action::Danmaku(_), Some(targets)) => {
                    targets.check(&state, batch_day)?;
                    targets.anchors
                }
                _ => anyhow::bail!("任务范围无效，请重新核对"),
            };
            state.running = true;
            state.paused = false;
            state.batch_timer.start(Instant::now());
            state.status = format!("{}：正在验证账号…", action.title());
            state.stats = Stats::default();
            state.revision += 1;
            batch_log.push(&state.status);
            if task_kind(&action).is_some() {
                state.begin_task(&action);
            } else {
                // 刷新/进页/进度查询不是用户任务，不能继续展示上一批已完成或失败的任务通知。
                state.task = None;
            }
            (state.uid, selected)
        };
        // 单独的线程驱动这轮异步请求并负责落盘。界面只通过共享快照、控制标记和通知与它交互。
        let thread_result = std::thread::Builder::new()
            .name("bili-medals".into())
            .spawn(move || {
                let outcome = (|| -> Result<()> {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    let result = runtime.block_on(worker.run(action.clone(), uid, selected));
                    // 业务处理已结束；限制运行时清理等待，避免系统 DNS 阻塞让界面一直显示停止中。
                    runtime.shutdown_timeout(Duration::from_secs(1));
                    result
                })();
                let snapshot = {
                    let mut state = worker.state.lock().unwrap();
                    // 业务已成功返回后，即使句柄在运行时清理期间析构，也不能将已发布的结果改成停止。
                    let stopped = outcome.is_err() && worker.stop.load(Ordering::Relaxed);
                    // 运行时初始化失败时还未进入 run；正常业务结束时 finish 幂等，保留其最终秒数。
                    state.batch_timer.finish(Instant::now());
                    // 外层保留原始动作，进页转为点赞后要结合写入类型判断。纯刷新失败时不回写快照，其他批次尽量保留部分进度。
                    let refreshing = action.is_refresh() && state.stats.write_kind.is_empty();
                    let save = state.refreshed_at > 0 && (outcome.is_ok() || !refreshing);
                    if let Err(error) = &outcome {
                        state.status = if stopped {
                            "勋章任务已停止，已发出请求的响应已保留".into()
                        } else if refreshing {
                            format!("刷新失败：{error:#}。可点击“刷新勋章墙”重试")
                        } else {
                            format!("{}中断：{error:#}", action.title())
                        };
                        if refreshing && state.refreshed_at > 0 {
                            state.status.push_str(" · 已保留上次结果");
                        }
                        if stopped {
                            worker.progress_log(state.status_text());
                        } else {
                            worker.log(state.status_text());
                        }
                    }
                    let phase = if stopped {
                        TaskPhase::Stopped
                    } else if outcome.is_err() {
                        TaskPhase::Failed
                    } else if state
                        .task
                        .as_ref()
                        .is_some_and(|task| task.phase == TaskPhase::Stopped)
                    {
                        // run_batch 已因保护性冷却提前收尾，外层不得覆盖为 Completed。
                        TaskPhase::Stopped
                    } else {
                        TaskPhase::Completed
                    };
                    state.sync_task(Some(phase));
                    state.paused = false;
                    state.revision += 1;
                    save.then(|| state.clone())
                };
                // 大勋章墙的序列化与写盘在共享锁外完成，避免阻塞界面读取。
                // 缓存保存结束前仍保持 running，防止新批次与旧批次持久化交叉。
                let saved = snapshot.as_ref().map_or(Ok(()), |s| {
                    save_batch(s, &worker.cache_dir, Some(action.title()))
                });
                let mut state = worker.state.lock().unwrap();
                state.running = false;
                state.paused = false;
                state.revision += 1;
                if let Err(error) = saved {
                    state.status.push_str(&format!("；缓存保存失败：{error:#}"));
                    worker.batch_log.push(&state.status_text());
                    worker.logs.lock().unwrap().log(state.status_text());
                    state.sync_task(Some(TaskPhase::Failed));
                } else {
                    state.sync_task(None);
                }
            });
        let thread = match thread_result {
            Ok(thread) => thread,
            Err(error) => {
                let mut state = state.lock().unwrap();
                state.batch_timer.finish(Instant::now());
                state.running = false;
                state.status = "创建勋章任务线程失败".into();
                state.set_task_phase(TaskPhase::Failed);
                state.revision += 1;
                return Err(error.into());
            }
        };
        Ok(Self {
            batch_log,
            stop,
            paused,
            pause_epoch,
            wake,
            thread: Some(thread),
        })
    }
    // running 覆盖最终写盘；用户控制只覆盖业务执行段。只读批次没有 task，也以业务计时冻结为界。
    // 控件显示及事件处理共用此判断，事件必须在同一把状态锁内复核并发布。
    pub(crate) fn can_control(&self, state: &MedalState) -> bool {
        state.running
            && state.batch_timer.started.is_some()
            && !self.finished()
            && !self.stop.load(Ordering::Relaxed)
            && state.task.as_ref().is_none_or(|task| {
                matches!(
                    task.phase,
                    TaskPhase::Preparing | TaskPhase::Running | TaskPhase::Paused
                )
            })
    }
    pub fn pause(&self, value: bool) {
        self.paused.store(value, Ordering::SeqCst);
        self.batch_log.push(if value {
            "已暂停勋章任务"
        } else {
            "已继续勋章任务"
        });
        // 即使暂停和恢复都发生在同一次排队等待内，也不能复用暂停前的弹幕确认。
        if value {
            self.pause_epoch.fetch_add(1, Ordering::SeqCst);
        }
        self.wake.notify_one();
    }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.notify_one();
    }
    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}
impl Drop for MedalRunner {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
struct Worker {
    // 一轮任务固定账号入口、日期与控制标记。网络等待在状态锁外进行，行更新再按主播 UID 回写。
    batch_log: BatchLog,
    api: Api,
    state: SharedMedals,
    logs: Shared,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    wake: Arc<tokio::sync::Notify>,
    pause_epoch: Arc<AtomicU64>,
    day: u64,
    cache_dir: PathBuf,
    #[cfg(test)]
    _test_cache: Option<worker_tests::TestCache>,
    // 仅性能回归用：关闭单次点赞前的随机等待，仍经过 ready/冷却/HTTP 限速与完全相同的业务路径。
    #[cfg(test)]
    fast_steps: bool,
}
impl Worker {
    fn log(&self, message: impl AsRef<str>) {
        self.batch_log.push(message.as_ref());
        self.logs
            .lock()
            .unwrap()
            .log(format!("勋章墙 · {}", message.as_ref()));
    }
    // 即使没有启动监控，整墙或单房实查也应及时落盘，不依赖下次保存勾选偏好。
    fn save_stream_events(&self) {
        let result = self.api.flush_stream_events(|events| {
            let mut db = crate::database::open(&self.cache_dir)?;
            crate::database::save_stream_events(&mut db, events)
        });
        if let Err(error) = result {
            self.log(format!("保存开关播观测失败，保留待重试：{error:#}"));
        }
    }
    fn progress_log(&self, message: impl AsRef<str>) {
        self.batch_log.push(message.as_ref());
        self.logs
            .lock()
            .unwrap()
            .event_with(crate::logging::LogEvent::Medal, |_| {
                format!("勋章墙 · {}", message.as_ref())
            });
    }
    // 暂停、恢复和停止都可以提前唤醒。即使没有通知，等待也至多持续一分钟或到下一个北京时间零点。
    async fn wait_control(&self, duration: Duration) {
        let midnight = 86400 - (now() + 8 * 3600) % 86400;
        let interval = duration.min(Duration::from_secs(midnight.min(60)));
        let _ = tokio::time::timeout(interval, self.wake.notified()).await;
    }

    async fn ready(&self) -> Result<()> {
        // 暂停不能屏蔽停止或跨日，恢复前也要先确认本轮仍有效。
        loop {
            ensure!(!self.stop.load(Ordering::Relaxed), "勋章任务已停止");
            ensure!(
                beijing_day(now()) == self.day,
                "已跨北京时间零点，请刷新勋章墙后重新执行"
            );
            if !self.paused.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.wait_control(Duration::from_secs(60)).await;
        }
    }
    /// 暂停时冻结剩余等待，恢复后继续计时。
    async fn delay(&self, milliseconds: u64) -> Result<()> {
        let mut left = Duration::from_millis(milliseconds);
        while !left.is_zero() {
            self.ready().await?;
            let start = tokio::time::Instant::now();
            self.wait_control(left).await;
            left = left.saturating_sub(start.elapsed());
        }
        self.ready().await
    }
    fn update(&self, anchor: u64, f: impl FnOnce(&mut Medal)) {
        let mut state = self.state.lock().unwrap();
        if let Some(medal) = state.medals.iter_mut().find(|m| m.anchor == anchor) {
            f(medal);
            state.rows_changed();
        }
    }
    async fn detail(&self, anchor: u64) -> Result<Tasks> {
        self.read_detail(anchor).await
    }
    // 只查当前主播的轻量详情并更新任务进度/已有奖励证据；不得在逐人提交后重取整墙。
    async fn read_detail(&self, anchor: u64) -> Result<Tasks> {
        self.ready().await?;
        let data = self.api.medal_detail(anchor).await?;
        // 请求可能在零点前发出、零点后返回。过期响应不能写入旧日期，也不能代替新批次的首次查询。
        ensure!(
            beijing_day(now()) == self.day,
            "任务详情已跨日，请刷新后重试"
        );
        let tasks = {
            let mut state = self.state.lock().unwrap();
            let medal = state
                .medals
                .iter_mut()
                .find(|m| m.anchor == anchor)
                .context("主播已不在当前勋章墙")?;
            let tasks = medal.apply_detail(&data, self.day)?;
            state.rows_changed();
            tasks
        };
        Ok(tasks)
    }
    async fn room(&self, anchor: u64) -> Result<(u64, u64, Instant)> {
        self.ready().await?;
        let profile = room_profile(&self.api, anchor).await?;
        let at = Instant::now();
        let room = profile.room;
        let observed = now();
        self.api
            .observe_stream(room, anchor, profile.live, at, observed);
        self.save_stream_events();
        let live = profile.live.context("直播状态未知，跳过操作")?;
        ensure!(room > 0, "无法获取房间号");
        self.update(anchor, |medal| {
            if medal.room != room || medal.live != Some(live) || !profile.title.is_empty() {
                medal.room_title = profile.title;
            }
            if medal.room != room {
                medal.invalidate_for_room_or_like();
            }
            medal.observe_live(room, Some(live), at, observed);
            medal.room = room;
            medal.cached_room = None;
            medal.room_verified = true;
            medal.link_only_room = false;
        });
        Ok((room, live, at))
    }
    /// 首次读取发布展示快照。读取失败后即使已有线上墙，也要重试恢复偏好。
    fn restore_cache(&self, uid: u64) {
        {
            let mut state = self.state.lock().unwrap();
            if state.uid == uid
                && !state.cache_read_failed
                && (state.cached_at.is_some() || state.refreshed_at > 0)
            {
                return;
            }
            if state.uid != 0 && state.uid != uid {
                state.clear_account();
            }
        }
        let cache = match load_cache(&self.cache_dir, uid) {
            Ok(cache) => cache,
            Err(error) if error.is::<CorruptLegacyJson>() => {
                self.log(format!("{error}，将从官方数据重建，保留旧文件"));
                None
            }
            Err(error) => {
                self.state.lock().unwrap().cache_read_failed = true;
                self.log(format!("本地勋章设置读取失败，恢复前不覆盖缓存：{error:#}"));
                return;
            }
        };
        let mut state = self.state.lock().unwrap();
        state.cache_read_failed = false;
        let Some(cache) = cache else {
            return;
        };
        state.uid = uid;
        state.saved_selection = cache
            .selection_saved
            .then(|| Arc::new(cache.selected.clone()));
        state.sync_details = cache.sync_details;
        state.auto_like = cache.auto_like && !cache.selected.is_empty();
        state.auto_danmaku_enabled = cache.auto_danmaku_enabled;
        state.auto_danmaku_offline_seconds = cache.auto_danmaku_offline_seconds.max(60);
        state.auto_danmaku_attempt_day = cache.auto_danmaku_attempt_day;
        state.auto_danmaku_attempted = cache.auto_danmaku_attempted;
        // 补读时可能已拿到在线墙，且用户已重新勾选。恢复已保存名单的同时保留非空草稿和较新的在线数据。
        if state.refreshed_at == 0 || state.selected.is_empty() {
            state.selected = cache.selected;
        }
        state.last_message = cache.last_message;
        if state.refreshed_at == 0 {
            state.cached_at = Some(cache.refreshed_at);
            state.medals = cache.medals;
            state.status = "正在后台更新勋章墙…".into();
        } else {
            // 首次读库失败后补读，与正常刷新共用同一套房间绑定规则。
            let rooms: HashMap<_, _> = cache.medals.iter().map(|m| (m.anchor, m)).collect();
            for row in &mut state.medals {
                if let Some(old) = rooms.get(&row.anchor) {
                    row.stream_times.merge(old.stream_times);
                    row.inherit_room(old);
                }
            }
        }
        state.rows_changed();
        state.wall_ready.notify_one();
    }
    async fn refresh(&mut self, uid: u64) -> Result<()> {
        self.load_wall(uid, false).await
    }
    async fn load_wall(&mut self, uid: u64, keep_notes: bool) -> Result<()> {
        // 普通刷新可替换展示值，批次中途与收尾刷新则保留已取得的同日进度、奖励和逐行结果。
        self.ready().await?;
        let data = self.api.medal_wall(uid).await?;
        // 有效期从响应到达时起算，若随后暂停，恢复时不能把等待过的墙当成刚取得的新数据。
        let received = now();
        let received_at = Instant::now();
        self.ready().await?;
        let mut medals = parse_wall(&data, self.day)?;
        for medal in medals
            .iter()
            .filter(|row| row.room > 0 && !row.link_only_room)
        {
            self.api
                .observe_stream(medal.room, medal.anchor, medal.live, received_at, received);
        }
        self.save_stream_events();
        let times = crate::database::stream_times(
            &self.cache_dir,
            &medals.iter().map(|row| row.anchor).collect::<Vec<_>>(),
        )?;
        for medal in &mut medals {
            if let Some(times) = times.get(&medal.anchor) {
                medal.stream_times.merge(*times);
            }
        }
        // 登录和墙查询期间短暂的数据库占用可能已经解除，在合并新墙前再试一次。
        if self.state.lock().unwrap().cache_read_failed {
            self.restore_cache(uid);
        }
        let mut state = self.state.lock().unwrap();
        ensure!(state.uid == 0 || state.uid == uid, "勋章墙账号已变化");
        // 墙接口与详情接口提供的字段不同，按主播合并有效信息，并限制任务进度为同一天。
        let previous: HashMap<_, _> = state.medals.iter().map(|m| (m.anchor, m)).collect();
        for medal in &mut medals {
            if let Some(old) = previous.get(&medal.anchor) {
                medal.inherit_room(old);
                medal.merge_stream_times(old, received_at, received);
                if keep_notes {
                    medal.note.clone_from(&old.note);
                }
                medal.free = old.free;
                medal.free_day = old.free_day;
                if old.got_feed_today(self.day) {
                    medal.feed_day = self.day;
                }
                // 批次内整墙可能落后于刚核实的任务详情，避免收尾时回退等级和累计值。
                if (keep_notes || old.local_danmaku_day == Some(self.day))
                    && old.wall_day == self.day
                {
                    medal.today_feed = medal.today_feed.max(old.today_feed);
                    if medal.day_limit == 0 {
                        medal.day_limit = old.day_limit;
                    }
                    if medal.level < old.level {
                        medal.level = old.level;
                        medal.intimacy = old.intimacy;
                        medal.next_intimacy = old.next_intimacy;
                    } else if medal.level == old.level {
                        medal.intimacy = medal.intimacy.max(old.intimacy);
                        if medal.next_intimacy == 0 {
                            medal.next_intimacy = old.next_intimacy;
                        }
                    }
                }
                if medal.lit.is_none() {
                    medal.lit = old.lit;
                }
                if medal.avatar_url.is_empty() {
                    medal.avatar_url.clone_from(&old.avatar_url);
                }
                // 同日完成记录按主播保留。已知换房后，旧缺口不能用于提交。
                if old.task_day == self.day {
                    medal.tasks = old.tasks.clone();
                    medal.task_day = old.task_day;
                    medal.detail_verified = old.detail_verified;
                    medal.danmaku_preview_only = old.danmaku_preview_only;
                    if old.task_room() != 0 && old.task_room() != medal.task_room() {
                        medal.invalidate_for_room_or_like();
                    }
                    medal.local_danmaku_day = old.local_danmaku_day;
                    medal.official_danmaku = old.official_danmaku.clone();
                }
            } else {
                medal.live_at = medal.live.map(|_| received_at);
            }
            medal.merge_monitor(&self.api);
        }
        let offline_observation_changed = medals.iter().any(|row| {
            state.saved_selection.as_ref().is_some_and(|ids| ids.contains(&row.anchor)) && previous
                .get(&row.anchor)
                .is_some_and(|old| old.stream_times.last_offline != row.stream_times.last_offline)
        });
        let auto_like_candidates: Vec<_> =
            if let Some(saved) = state.saved_selection.as_deref().filter(|_| state.auto_like) {
                medals
                    .iter()
                    .filter(|row| {
                        saved.contains(&row.anchor)
                            && row.live == Some(1)
                            && row.task_room() > 0
                            && previous.get(&row.anchor).is_none_or(|old| {
                                old.live != Some(1) || old.task_room() != row.task_room()
                            })
                            && !Action::AutoLike.completed(row, self.day)
                    })
                    .map(|row| row.anchor)
                    .collect()
            } else {
                Vec::new()
            };
        drop(previous);
        state.auto_like_pending.extend(auto_like_candidates);
        // 仅首次且从未保存选择时默认选中直播主播；已保存空选择也必须尊重。
        if state.refreshed_at == 0 && state.saved_selection.is_none() && !state.cache_read_failed {
            state.selected = medals
                .iter()
                .filter(|m| m.live == Some(1))
                .map(|m| m.anchor)
                .collect();
        } else {
            let present: HashSet<_> = medals.iter().map(|m| m.anchor).collect();
            state.selected.retain(|anchor| present.contains(anchor));
            if let Some(saved) = &mut state.saved_selection {
                Arc::make_mut(saved).retain(|anchor| present.contains(anchor));
            }
            state.auto_like = state.auto_like_enabled();
        }
        state.uid = uid;
        state.medals = medals;
        state.refreshed_at = received;
        state.cached_at = None;
        if offline_observation_changed {
            state.auto_danmaku_checked_day = 0;
        }
        if !keep_notes {
            state.status = format!(
                "已加载 {} 个勋章，已选 {} 个主播",
                state.medals.len(),
                state.selected.len()
            );
        }
        state.rows_changed();
        state.wall_ready.notify_one();
        Ok(())
    }
    async fn run(
        &mut self,
        action: Action,
        expected_uid: u64,
        selected: BTreeSet<u64>,
    ) -> Result<()> {
        self.state
            .lock()
            .unwrap()
            .batch_timer
            .start_if_idle(Instant::now());
        let refresh = action.is_refresh();
        let result = self.run_batch(action, expected_uid, selected).await;
        // 正常、停止和任意 ? 提前返回共用收尾，结束后不再随 UI tick 增长。
        let mut state = self.state.lock().unwrap();
        state.batch_timer.finish(Instant::now());
        state.paused = false;
        state.revision += 1;
        let final_status = result.is_ok().then(|| state.status_text());
        drop(state);
        self.save_stream_events();
        // 最终日志读取已冻结的计时快照，与完成态 UI 显示一致。
        if let Some(status) = final_status {
            if refresh || self.api.cooldown_seconds() == 0 {
                self.progress_log(status);
            } else {
                self.log(status);
            }
        }
        result
    }
    async fn run_batch(
        &mut self,
        action: Action,
        expected_uid: u64,
        selected: BTreeSet<u64>,
    ) -> Result<()> {
        self.ready().await?;
        let refresh = action.is_refresh();
        let local_uid = self.api.local_medal_uid();
        // 本地账号只用于提前展示对应缓存。登录接口确认身份前，不能据此启动任务或沿用上一账号的选择。
        if refresh {
            if let Some(uid) = local_uid {
                self.restore_cache(uid);
            }
        }
        // 缓存加载、等待工作台核验及复用最近身份均可能绕过 HTTP 排队时的暂停检查。
        self.ready().await?;
        let identity = self.api.medal_identity().await;
        self.ready().await?;
        let (uid, account) = identity?;
        if uid == 0 {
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
        if quick || (refresh && local_uid.is_none()) {
            self.restore_cache(uid);
        }
        // 只有进页动作检查自动点赞偏好。手动刷新即使恢复了同样的偏好，也只更新墙和可选的明细。
        let automatic =
            matches!(action, Action::Enter) && self.state.lock().unwrap().auto_like_due(self.day);
        let action = if automatic { Action::LikeSaved } else { action };
        let quick = matches!(action, Action::LikeSaved);
        let selected = if quick {
            let state = self.state.lock().unwrap();
            state
                .saved_selection
                .as_deref()
                .cloned()
                .unwrap_or_default()
        } else {
            selected
        };
        self.ready().await?;
        {
            let mut state = self.state.lock().unwrap();
            ensure!(!self.stop.load(Ordering::Relaxed), "勋章任务已停止");
            state.account = account;
            if automatic {
                state.begin_task(&action);
            }
            if !matches!(action, Action::Progress) {
                state.status = "正在更新勋章墙…".into();
            }
            let phase = if state.paused {
                TaskPhase::Paused
            } else {
                TaskPhase::Running
            };
            state.set_task_phase(phase);
            state.revision += 1;
        }
        if action.is_refresh() {
            self.refresh(uid).await?;
            self.sync_selected_details().await?;
            return Ok(());
        }
        // 已完成的主播无需再确认直播状态，也不应使其余主播的有效整墙失效。
        // local_done 与待处理队列分开：前者仍计入本轮总进度，后者只从已确认的选择名单取目标。
        let mut local_done = HashSet::new();
        if !matches!(action, Action::Progress) {
            let refresh_wall = {
                let mut state = self.state.lock().unwrap();
                local_done.extend(
                    state
                        .medals
                        .iter()
                        .filter(|m| selected.contains(&m.anchor) && action.completed(m, self.day))
                        .map(|m| m.anchor),
                );
                if local_done.is_empty() {
                    !state.reuse_wall(&self.api, uid, &selected, &action)
                } else if local_done.len() == selected.len() {
                    state.refreshed_at == 0
                } else {
                    let pending = selected
                        .iter()
                        .copied()
                        .filter(|id| !local_done.contains(id))
                        .collect();
                    !state.reuse_wall(&self.api, uid, &pending, &action)
                }
            };
            if refresh_wall {
                self.refresh(uid).await?;
            }
        }
        let offline_threshold = matches!(action, Action::AutoDanmaku(_)).then(|| {
            self.state
                .lock()
                .unwrap()
                .auto_danmaku_offline_seconds
                .max(60)
        });
        if quick && selected.is_empty() {
            anyhow::bail!("当前账号没有已保存的主播，请先勾选并保存选择");
        }
        // 本地跳过和未入队者不会进入逐人执行循环；直接记录本轮的判断，不读取旧卡片备注。
        let mut skipped = Vec::new();
        let mut medals = {
            let mut state = self.state.lock().unwrap();
            let mut queue = Vec::new();
            let mut missing_room = 0;
            for row in state
                .medals
                .iter_mut()
                .filter(|m| selected.contains(&m.anchor))
            {
                if local_done.contains(&row.anchor) {
                    let task = if action.is_like() { "点赞" } else { "弹幕" };
                    row.note = format!("今日{task}任务已完成，已在本地跳过");
                    skipped.push(format!(
                        "{}：{}",
                        crate::model::host_name(&row.name),
                        row.note
                    ));
                    continue;
                }
                let reason = match (&action, row.live) {
                    (Action::Progress, _) => None,
                    (Action::AutoDanmaku(_), _)
                        if !row.offline_long_enough(now(), offline_threshold.unwrap()) =>
                    {
                        Some("未确认达到下播时长")
                    }
                    (_, None) => Some("直播状态未知"),
                    (Action::Danmaku(_) | Action::AutoDanmaku(_), Some(1)) => Some("正在直播"),
                    (Action::Danmaku(_) | Action::AutoDanmaku(_), _) => None,
                    (_, Some(1)) if row.task_room() == 0 => {
                        missing_room += 1;
                        Some("最新勋章墙缺少房间号")
                    }
                    (_, Some(1)) => None,
                    _ => Some("未开播或轮播"),
                };
                if let Some(reason) = reason {
                    row.note = format!("未入队 · {reason}");
                    skipped.push(format!(
                        "{}：{}",
                        crate::model::host_name(&row.name),
                        row.note
                    ));
                } else {
                    let mut target = row.clone();
                    if action.is_like() {
                        // 入队就固定任务房间，期间的新观测不能把写入转给另一间房。
                        target.room = row.task_room();
                    }
                    queue.push(target);
                }
            }
            if action.is_like() {
                // 进页或手动点赞已接管这些主播，停止或失败后不能由后台重放。
                state
                    .auto_like_pending
                    .retain(|anchor| !selected.contains(anchor));
            }
            if !skipped.is_empty() {
                state.rows_changed();
            }
            if queue.len() + skipped.len() < selected.len() {
                let present: HashSet<_> = state.medals.iter().map(|row| row.anchor).collect();
                for id in selected.iter().filter(|id| !present.contains(id)) {
                    let reason = if local_done.contains(id) {
                        "今日已完成，已在本地跳过"
                    } else {
                        "未入队 · 不在最新勋章墙"
                    };
                    skipped.push(format!("UID {id}：{reason}"));
                }
            }
            state.stats.total = queue.len() + local_done.len();
            state.stats.done = local_done.len();
            state.stats.skipped = local_done.len();
            state.stats.already_done = local_done.len();
            state.stats.missing_room = missing_room;
            state.stats.write_kind = if action.is_like() {
                "点赞"
            } else if matches!(action, Action::Danmaku(_) | Action::AutoDanmaku(_)) {
                "弹幕"
            } else {
                ""
            };
            // 仅复用发送本来就可使用的详情，不为通知额外预读网络。
            // 保留已知部分，未确认的主播在发送前逐个补齐。
            if matches!(action, Action::Danmaku(_) | Action::AutoDanmaku(_)) {
                let planned = danmaku_plan(&queue, self.day);
                if let Some(task) = &mut state.task {
                    publish_danmaku_plan(task, planned);
                }
            }
            queue
        };
        // 未入队数量与跳过数量不同：状态不符、缺房间或墙中已不存在的选择不会变成一次执行失败。
        let excluded = selected
            .len()
            .saturating_sub(medals.len() + local_done.len());
        let mut selection = format!(
            "已选 {} 位，符合条件 {} 位，未入队 {excluded} 位",
            selected.len(),
            medals.len()
        );
        if !local_done.is_empty() {
            selection.push_str(&format!("，本地跳过已完成任务 {} 位", local_done.len()));
        }
        self.progress_log(format!("{} · {selection}", action.title()));
        for message in skipped {
            self.batch_log.push(&message);
        }
        {
            let mut state = self.state.lock().unwrap();
            if let Action::Danmaku(message) = &action {
                // 临时手动发送不能替换用户明确保存的自动弹幕。
                if !state.auto_danmaku_enabled {
                    state.last_message = message.clone();
                    state.durable_revision += 1;
                }
            }
            state.status = format!("{} · {selection}", action.title());
            state.sync_task(None);
            state.revision += 1;
        }
        // 冷却期间停止整批，未开始的主播不计为失败，也不在冷却结束时重放。
        let mut live_rooms = None;
        // 收尾整墙刷新覆盖本批所有已尝试的点赞；若中途因开播快照到期刷新过，该刷新已覆盖的提交不再重复取墙。
        let mut refreshed_after = 0;
        let mut last_like_return: Option<std::time::Instant> = None;
        let auto_like = matches!(action, Action::AutoLike);
        let total = medals.len();
        for (index, medal) in medals.iter_mut().enumerate() {
            if self.api.cooldown_seconds() > 0 {
                break;
            }
            self.ready().await?;
            if self.api.cooldown_seconds() > 0 {
                break;
            }
            // 若间隔会跨过开播快照有效期，先等再刷新，避免拿过期房间发起任务。
            if let Some(last) = last_like_return {
                let left = self
                    .api
                    .medal_like_gap_ms
                    .saturating_sub(last.elapsed().as_millis() as u64);
                let expires = self
                    .state
                    .lock()
                    .unwrap()
                    .needs_refresh(now().saturating_add(left.div_ceil(1000)));
                if left > 0 && expires {
                    self.delay(left).await?;
                    if self.api.cooldown_seconds() > 0 {
                        break;
                    }
                }
            }
            if action.is_like()
                && !self.state.lock().unwrap().like_status_fresh(
                    &self.api,
                    medal.anchor,
                    medal.room,
                    auto_like,
                )
            {
                self.load_wall(uid, true).await?;
                let state = self.state.lock().unwrap();
                ensure!(!state.needs_refresh(now()), "开播状态已过期，请重新开始");
                refreshed_after = state.stats.sent;
                // 新墙只用于剔除下播、换房或已消失的目标。沿用原队列，途中才开播的主播留到下一批。
                live_rooms = Some(
                    state
                        .medals
                        .iter()
                        .filter(|m| m.live == Some(1) && m.task_room() > 0)
                        .map(|m| (m.anchor, (m.task_room(), m.live_at)))
                        .collect::<HashMap<_, _>>(),
                );
            }
            let removed = live_rooms
                .as_ref()
                .is_some_and(|rooms| match rooms.get(&medal.anchor) {
                    Some(&(room, at)) if room == medal.room => {
                        medal.live_at = at;
                        false
                    }
                    _ => true,
                });
            // 排队中已经下播或换房，连任务详情和心跳也跳过。发送前仍会再检查一次。
            if !removed && action.is_like() {
                medal.merge_monitor(&self.api);
            }
            if auto_like {
                medal.detail_verified = false;
            }
            let changed = removed || action.is_like() && medal.live != Some(1);
            {
                let mut state = self.state.lock().unwrap();
                state.status = format!(
                    "{} {}/{} · 当前：{}",
                    action.title(),
                    state.stats.done + 1,
                    state.stats.total,
                    crate::model::host_name(&medal.name)
                );
                state.sync_task(None);
                state.revision += 1;
            }
            let mut like_before = None;
            let result = match &action {
                Action::Progress => self.detail(medal.anchor).await.map(|_| true),
                Action::Like | Action::LikeSaved | Action::AutoLike if changed => Ok(false),
                Action::Like | Action::LikeSaved | Action::AutoLike => self
                    .like(uid, medal, &mut last_like_return, auto_like)
                    .await
                    .map(|submitted| {
                        like_before = submitted;
                        like_before.is_some()
                    }),
                Action::Danmaku(message) => self.send(medal, message, index + 1 == total).await,
                Action::AutoDanmaku(message) => {
                    self.send_checked(medal, message, index + 1 == total, offline_threshold)
                        .await
                }
                Action::Refresh | Action::Enter => unreachable!(),
            };
            // 提交前的进度仍供界面显示，只有复查成功才能据此判断完成或进度未变。
            let (progress, like_unchanged, locally_full) = {
                let state = self.state.lock().unwrap();
                let after = state
                    .medals
                    .iter()
                    .find(|m| {
                        m.anchor == medal.anchor && m.task_day == self.day && m.detail_verified
                    })
                    .and_then(|m| {
                        if action.is_like() {
                            m.tasks.like.as_ref()
                        } else {
                            m.confirmed_danmaku(self.day)
                        }
                    });
                let locally_full = matches!(action, Action::Danmaku(_) | Action::AutoDanmaku(_))
                    && state.medals.iter().any(|m| {
                        m.anchor == medal.anchor
                            && m.local_danmaku_day == Some(self.day)
                            && m.tasks.danmaku.as_ref().is_some_and(|p| p.done)
                    });
                (
                    after.map(|p| p.done),
                    like_before
                        .as_ref()
                        .is_some_and(|before| Some(before) == after),
                    locally_full,
                )
            };
            // 成功只表示写接口接受；是否完成、是否无进展，都必须来自写后的已确认详情。
            let note = match &result {
                Ok(true) if !matches!(action, Action::Progress) => match progress {
                    Some(true) => "请求已接受 · 已确认任务完成".into(),
                    Some(false) if like_unchanged => {
                        "请求已接受 · 点赞进度未变，可能已达当日点赞上限或进度更新延迟".into()
                    }
                    Some(false) => "请求已接受 · 官方进度尚未完成".into(),
                    None => "请求已接受 · 任务进度待确认".into(),
                },
                Ok(true) => format!("{}完成", action.title()),
                Ok(false) if changed => "开播状态或房间已变化，已跳过".into(),
                Ok(false) if progress == Some(true) => if action.is_like() {
                    "今日点赞任务已完成，已跳过"
                } else {
                    "今日弹幕任务已完成，已跳过"
                }
                .into(),
                Ok(false) if locally_full => "已接受弹幕的本地进度已达目标，官方进度待确认".into(),
                Ok(false) => "接口未返回对应任务，已跳过".into(),
                Err(error) => format!("{}失败：{error:#}", action.title()),
            };
            let mut message = format!("{}：{note}", crate::model::host_name(&medal.name));
            if let Some(before) = like_before {
                message.push_str(&format!(
                    "（点赞前 {}/{}，click_time={}）",
                    before.current,
                    before.target,
                    before.like_clicks()
                ));
            }
            if result.is_err() {
                self.log(message);
            } else {
                self.progress_log(message);
            }
            // 进度条已表达本次查询结果，成功时同时移除上一轮的失败提示。
            self.update(medal.anchor, |row| {
                if matches!(&action, Action::Progress) && result.is_ok() {
                    row.note.clear();
                } else {
                    row.note = note;
                }
            });
            {
                let mut state = self.state.lock().unwrap();
                state.stats.done += 1;
                if !changed && !matches!(action, Action::Progress) {
                    match (&result, progress) {
                        (Ok(true), Some(true)) => state.stats.confirmed += 1,
                        (Ok(false), Some(true)) => state.stats.already_done += 1,
                        (Ok(false), _) if !locally_full => state.stats.missing_task += 1,
                        _ => {}
                    }
                }
                match result {
                    Ok(true) => state.stats.ok += 1,
                    Ok(false) => state.stats.skipped += 1,
                    Err(_) => state.stats.failed += 1,
                }
                state.status = format!(
                    "{} {}",
                    action.title(),
                    state.stats.batch_progress(excluded)
                );
                state.sync_task(None);
                state.revision += 1;
            }
        }
        let mut finish_note = String::new();
        // 详情不一定带亲密度和升级信息。点赞沿用原有收尾刷新，弹幕有被接受的提交时也刷新一次。
        let refresh_rewards = {
            let state = self.state.lock().unwrap();
            action.is_like() && state.stats.sent > refreshed_after
                || matches!(action, Action::Danmaku(_) | Action::AutoDanmaku(_))
                    && state.stats.accepted > 0
        };
        if refresh_rewards && self.api.cooldown_seconds() == 0 {
            self.ready().await?;
            {
                let mut state = self.state.lock().unwrap();
                state.status.push_str(" · 正在刷新整墙…");
                state.sync_task(None);
                state.revision += 1;
            }
            finish_note = match self.load_wall(uid, true).await {
                Ok(()) => " · 整墙已刷新".to_owned(),
                Err(error) => format!(" · 整墙刷新失败，已保留结果：{error:#}"),
            };
        }
        if automatic && self.api.cooldown_seconds() == 0 {
            let summary = self.state.lock().unwrap().status.clone();
            // 排除整批点赞队列，包括跳过的主播。收尾只补查队列外的勾选项，避免覆盖队列内的处理结果。
            let mut checked = local_done;
            checked.extend(medals.iter().map(|m| m.anchor));
            self.sync_details_except(&checked).await?;
            let state = self.state.lock().unwrap();
            if state.status != summary {
                finish_note.push_str(&format!(" · {}", state.status));
            }
        }
        let mut state = self.state.lock().unwrap();
        ensure!(!self.stop.load(Ordering::Relaxed), "勋章任务已停止");
        // 收尾刷新和明细同步也可能排队，最终耗时必须在它们结束后计算。
        let summary = if state.stats.done == 0 {
            selection
        } else {
            state.stats.batch_progress(excluded)
        };
        state.status = format!("{} {summary}{finish_note}", action.title());
        if !state.stats.write_kind.is_empty() {
            self.progress_log(state.stats.summary());
        }
        let remaining = self.api.cooldown_seconds();
        let finish_phase =
            task_finish_phase(true, false, remaining, state.stats.done, state.stats.total);
        if remaining > 0 {
            let pending = state.stats.total - state.stats.done;
            state.status.push_str(&format!(
                " · 保护性冷却剩余约 {remaining} 秒，本轮停止，{pending} 位未执行"
            ));
        } else {
            state.status.push_str(" · 本轮结束");
        }
        state.paused = false;
        state.sync_task(Some(finish_phase));
        state.revision += 1;
        Ok(())
    }
    async fn sync_selected_details(&self) -> Result<()> {
        self.sync_details_except(&HashSet::new()).await
    }
    // 只补查当前勾选且上次储存值为正的主播。持锁提取名单后再逐个请求，单项失败保留旧值，遇到冷却则停止。
    async fn sync_details_except(&self, checked: &HashSet<u64>) -> Result<()> {
        let anchors: Vec<_> = {
            let state = self.state.lock().unwrap();
            if !state.sync_details {
                return Ok(());
            }
            state
                .medals
                .iter()
                .filter(|m| {
                    state.selected.contains(&m.anchor)
                        && m.free.unwrap_or(0) > 0
                        && !checked.contains(&m.anchor)
                })
                .map(|m| (m.anchor, m.name.clone()))
                .collect()
        };
        if anchors.is_empty() {
            return Ok(());
        }
        let (mut ok, mut failed) = (0, 0);
        for (anchor, name) in &anchors {
            self.ready().await?;
            if self.api.cooldown_seconds() > 0 {
                break;
            }
            {
                let mut state = self.state.lock().unwrap();
                state.status = format!("同步已选主播明细 {}/{}", ok + failed + 1, anchors.len());
                state.sync_task(None);
                state.revision += 1;
            }
            match self.detail(*anchor).await {
                Ok(_) => {
                    ok += 1;
                    self.batch_log
                        .push(&format!("{}：已同步明细", crate::model::host_name(name)));
                }
                Err(error) => {
                    self.ready().await?;
                    failed += 1;
                    self.batch_log.push(&format!(
                        "{}：同步明细失败：{error:#}",
                        crate::model::host_name(name)
                    ));
                    self.update(*anchor, |m| m.note = format!("同步明细失败：{error:#}"));
                }
            }
        }
        let mut state = self.state.lock().unwrap();
        state.status = format!(
            "勋章墙已刷新 · 明细成功 {ok} / 失败 {failed} / 未执行 {}",
            anchors.len() - ok - failed
        );
        if self.api.cooldown_seconds() > 0 {
            state.status.push_str(" · 账号冷却中");
        }
        state.sync_task(None);
        state.revision += 1;
        Ok(())
    }
    async fn sync_after_write(&self, medal: &Medal) {
        // 只有新的服务端响应能确认任务进度，不能因写接口返回成功就在本地补满任务。
        if self.stop.load(Ordering::Relaxed) || self.api.cooldown_seconds() > 0 {
            return;
        }
        if let Err(error) = self.read_detail(medal.anchor).await {
            self.log(format!(
                "{}：请求已处理，进度刷新失败：{error:#}",
                crate::model::host_name(&medal.name)
            ));
        }
    }
    /// 仅在接口接受时返回计算本次点击量所用的进度，供复查对比。
    async fn like(
        &self,
        uid: u64,
        medal: &Medal,
        last_return: &mut Option<std::time::Instant>,
        auto_like: bool,
    ) -> Result<Option<Progress>> {
        // 入队时已固定房间号；未知、未开播或缺房间号一律不发请求。
        if medal.live != Some(1) {
            return Ok(None);
        }
        let room = medal.room;
        ensure!(room > 0, "最新勋章墙未提供有效房间号，请刷新后重试");
        let task = match medal.daily_tasks(self.day) {
            Some(tasks) => tasks.like.clone(),
            None => self.detail(medal.anchor).await?.like,
        };
        let Some(task) = task else {
            return Ok(None);
        };
        let clicks = task.like_clicks();
        if clicks == 0 {
            return Ok(None);
        }
        if let Err(error) = self.api.medal_heartbeat(room).await {
            if self.api.cooldown_seconds() > 0 {
                return Err(error).context("心跳触发冷却，未发送点赞");
            }
            self.log(format!(
                "{}：观看心跳未确认：{error:#}",
                crate::model::host_name(&medal.name)
            ));
        }
        // 进度核对和下一个主播的查询已消耗部分间隔。剩余等待与心跳后的等待重叠，不占用账号 HTTP 队列。
        let remaining = last_return.map_or(0, |last| {
            self.api
                .medal_like_gap_ms
                .saturating_sub(last.elapsed().as_millis() as u64)
        });
        let wait = remaining.max(jitter(800, 701));
        #[cfg(test)]
        let wait = if self.fast_steps { 0 } else { wait };
        self.delay(wait).await?;
        let started = Arc::new(AtomicBool::new(false));
        let monitor = self.api.clone();
        let wall = self.state.clone();
        let (anchor, checked) = (medal.anchor, medal.live_at);
        let api = self
            .api
            .with_write_started(started.clone())
            .with_additional_write_guard(Arc::new(move || {
                if let Some(read) = monitor
                    .recent_room(anchor, room)
                    .filter(|r| Some(r.at) > checked)
                {
                    ensure!(
                        read.anchor == anchor && read.room == room && read.live == 1,
                        "工作台已确认下播或换房，取消点赞"
                    );
                }
                ensure!(
                    wall.lock()
                        .unwrap()
                        .like_status_fresh(&monitor, anchor, room, auto_like),
                    "开播状态已过期，未发送点赞"
                );
                Ok(())
            }));
        let result = api.like_medal(uid, room, anchor, clicks).await;
        if started.load(Ordering::Relaxed) {
            *last_return = Some(std::time::Instant::now());
            self.count_sent(anchor, &result);
            // 失败/拒绝/待确认同样复查该主播的真实进度；奖励与等级留到批次收尾的一次整墙刷新。
            self.sync_after_write(medal).await;
        }
        // 响应丢失或被拒绝都消耗本次尝试，不在本轮自动重发 POST。
        result?;
        Ok(Some(task))
    }
    // 点赞只撤销确认；弹幕成功时三项展示在同一次发布中推进，官方确认仍等待详情。
    fn count_sent(&self, anchor: u64, result: &Result<()>) {
        self.count_write(anchor, result, false);
    }
    fn count_write(&self, anchor: u64, result: &Result<()>, danmaku: bool) {
        // 仅请求已进入发送阶段时调用。明确业务拒绝与无可用响应分别统计，二者都撤销旧缺口的复用资格。
        let mut state = self.state.lock().unwrap();
        let same_account = state.uid > 0
            && self
                .api
                .local_medal_uid()
                .is_none_or(|uid| uid == state.uid);
        if let Some(row) = state.medals.iter_mut().find(|m| m.anchor == anchor) {
            if danmaku {
                if result.is_ok() && same_account && beijing_day(now()) == self.day {
                    row.accept_danmaku(self.day);
                }
                row.detail_verified = false;
                row.danmaku_preview_only = false;
            } else {
                row.invalidate_for_room_or_like();
            }
        }
        state.stats.sent += 1;
        match result {
            Ok(()) => state.stats.accepted += 1,
            Err(error) if error.is::<crate::api::MedalRejected>() => state.stats.rejected += 1,
            Err(_) => {}
        }
        if danmaku {
            state.sync_task(None);
        }
        state.rows_changed();
    }
    async fn send(&self, medal: &Medal, message: &str, last_host: bool) -> Result<bool> {
        self.send_checked(medal, message, last_host, None).await
    }

    fn reserve_auto_danmaku(&self, anchor: u64) -> Result<bool> {
        let snapshot = {
            let mut state = self.state.lock().unwrap();
            ensure!(
                self.day == beijing_day(now()) && state.auto_danmaku_attempt_day <= self.day,
                "自动弹幕日期已变化，未发送"
            );
            ensure!(
                state.uid > 0
                    && self
                        .api
                        .local_medal_uid()
                        .is_none_or(|uid| uid == state.uid)
                    && state.auto_danmaku_enabled
                    && state
                        .saved_selection
                        .as_ref()
                        .is_some_and(|ids| ids.contains(&anchor)),
                "账号或自动弹幕设置已变化，未发送"
            );
            if state.auto_danmaku_attempt_day != self.day {
                state.auto_danmaku_attempt_day = self.day;
                state.auto_danmaku_attempted.clear();
            }
            if !state.auto_danmaku_attempted.insert(anchor) {
                return Ok(false);
            }
            state.durable_revision += 1;
            state.clone()
        };
        // 单批次串行写缓存；只在状态锁内占位和取快照。失败不发送，也不撤销可能已提交的占位。
        save_cache_to(&snapshot, &self.cache_dir).context("自动弹幕尝试记录保存失败，未发送")?;
        Ok(true)
    }

    // 首次写入前替换本主播的入队预算。暂停重查时覆盖旧值，写后复查不能把计划扣成剩余量。
    fn revise_danmaku_plan(&self, previous: &mut Option<u64>, budget: u64) {
        if *previous == Some(budget) {
            return;
        }
        let mut state = self.state.lock().unwrap();
        let Some(task) = state.task.as_mut().filter(|t| t.kind == TaskKind::Danmaku) else {
            return;
        };
        let Some((known, pending)) = task.partial_plan.or_else(|| task.total.map(|n| (n, 0)))
        else {
            return;
        };
        let next = match previous.replace(budget) {
            Some(old) => (known - old + budget, pending),
            None => (known + budget, pending - 1),
        };
        publish_danmaku_plan(task, next);
        state.revision += 1;
    }

    async fn send_checked(
        &self,
        medal: &Medal,
        message: &str,
        last_host: bool,
        offline_threshold: Option<u64>,
    ) -> Result<bool> {
        // accepted 累积本主播是否至少有一条被接受；remaining 只减不增，详情更新不能补回已尝试预算。
        if !matches!(medal.live, Some(0 | 2)) {
            return Ok(false);
        }
        let mut accepted = false;
        let mut reserved = false;
        let mut remaining = MAX_DANMAKU_PER_HOST;
        let mut planned = cached_danmaku_budget(medal, self.day);
        let mut expected_room = medal.room;
        let mut force_room_check = false;
        // 仅首次可用入队进度。写后、暂停恢复或排队重试均须重新确认，防止重复发送。
        let mut initial =
            if offline_threshold.is_some() || medal.local_danmaku_day == Some(self.day) {
                None
            } else {
                medal.daily_tasks(self.day)
            };
        loop {
            self.ready().await?;
            // 从详情查询到写入放行必须属于同一个暂停周期。中途即使已恢复，也要让旧的任务和房间检查作废。
            let epoch = self.pause_epoch.load(Ordering::SeqCst);
            let task = match initial.take() {
                Some(tasks) if epoch == 0 => tasks.danmaku.clone(),
                _ => self.read_detail(medal.anchor).await?.danmaku,
            };
            if self.pause_epoch.load(Ordering::SeqCst) != epoch {
                continue;
            }
            let Some(task) = task.filter(|p| !p.done && p.current < p.target && remaining > 0)
            else {
                if !accepted {
                    self.revise_danmaku_plan(&mut planned, 0);
                }
                return Ok(accepted);
            };
            let missing = task.target.saturating_sub(task.current);
            ensure!(
                missing <= MAX_DANMAKU_PER_HOST,
                "弹幕任务缺口超过{MAX_DANMAKU_PER_HOST}条，请核对官方任务后再试"
            );
            // 服务端进度可能滞后。新详情只能收紧本轮剩余条数，不能补回已提交的额度。
            remaining = remaining.min(missing);
            // 官方读数滞后也不能补发已接受的条数；先完成本轮官方复查，再用展示下限收紧预算。
            {
                let state = self.state.lock().unwrap();
                if let Some(row) = state
                    .medals
                    .iter()
                    .find(|m| m.anchor == medal.anchor && m.local_danmaku_day == Some(self.day))
                {
                    if let Some(displayed) = &row.tasks.danmaku {
                        remaining = remaining.min(task.target.saturating_sub(displayed.current));
                    }
                }
            }
            if !accepted {
                self.revise_danmaku_plan(&mut planned, remaining);
            }
            if remaining == 0 {
                return Ok(accepted);
            }
            // 换主播或重开任务也先等满间隔，再核实房间，避免沿用等待前的开播状态。
            self.api.wait_danmaku_gap().await?;
            self.ready().await?;
            if self.pause_epoch.load(Ordering::SeqCst) != epoch {
                continue;
            }
            // 仅有官方缺口时预占一轮；该主播余下条数和未发送的重查沿用此次预占。
            // 写盘可能跨日、暂停或停止，故在最终房间复核和 HTTP 写守卫之前完成。
            if offline_threshold.is_some() && !reserved {
                if !self.reserve_auto_danmaku(medal.anchor)? {
                    self.revise_danmaku_plan(&mut planned, 0);
                    return Ok(false);
                }
                reserved = true;
                self.ready().await?;
                if self.pause_epoch.load(Ordering::SeqCst) != epoch {
                    continue;
                }
            }
            // 每条弹幕需独立证据。发送间隔至少 5 秒，故上条使用的观测不能再命中。暂停后强制实查。
            let anchor = medal.anchor;
            let cached = self.api.recent_room(anchor, expected_room).filter(|r| {
                !force_room_check
                    && epoch == 0
                    && r.anchor == anchor
                    && r.room == expected_room
                    && r.at.elapsed() < DANMAKU_ROOM_TTL
                    && (Some(r.at) >= medal.live_at || Some(r.live) == medal.live)
            });
            let (room, live, checked) = if let Some(read) = cached {
                self.update(anchor, |m| {
                    m.merge_monitor(&self.api);
                });
                (read.room, read.live, read.at)
            } else {
                self.room(anchor).await?
            };
            if self.pause_epoch.load(Ordering::SeqCst) != epoch {
                continue;
            }
            // 墙未提供房间号时允许首次查询补齐。确定后整轮绑定同一房间，防止把剩余条数转到另一个房间。
            ensure!(
                expected_room == 0 || room == expected_room,
                "主播房间号已变化，请重新刷新任务"
            );
            expected_room = room;
            ensure!(live != 1, "主播已开播，已停止该主播的弹幕任务");
            if let Some(threshold) = offline_threshold {
                let state = self.state.lock().unwrap();
                if !state
                    .medals
                    .iter()
                    .any(|row| row.anchor == anchor && row.offline_long_enough(now(), threshold))
                {
                    return Ok(accepted);
                }
            }
            let started = Arc::new(AtomicBool::new(false));
            let current = self.pause_epoch.clone();
            let monitor = self.api.clone();
            let api = self
                .api
                .with_write_started(started.clone())
                .with_additional_write_guard(Arc::new(move || {
                    ensure!(
                        current.load(Ordering::SeqCst) == epoch,
                        "暂停后需重新确认弹幕任务和开播状态"
                    );
                    if let Some(read) = monitor.recent_room(anchor, room).filter(|r| r.at > checked)
                    {
                        ensure!(
                            read.anchor == anchor && read.room == room && read.live != 1,
                            "工作台已确认开播或换房，取消弹幕"
                        );
                    }
                    ensure!(
                        cached.is_none() || checked.elapsed() < DANMAKU_ROOM_TTL,
                        "工作台开播状态已过期"
                    );
                    Ok(())
                }));
            let result = api.medal_danmaku(room, message).await;
            // 限速排队可能跨过一次暂停。只有确定尚未进入发送阶段的请求才可重新核对。
            let sent = started.load(Ordering::Relaxed);
            if sent {
                self.count_write(anchor, &result, true);
            } else {
                if self.paused.load(Ordering::SeqCst)
                    || self.pause_epoch.load(Ordering::SeqCst) != epoch
                {
                    continue;
                }
                if cached.is_some() && checked.elapsed() >= DANMAKU_ROOM_TTL {
                    // HTTP 间隔可长达 10 秒，下一次强制实查，避免每次排队都让短期观测失效。
                    force_room_check = true;
                    continue;
                }
            }
            if let Err(error) = result {
                if sent {
                    self.sync_after_write(medal).await;
                }
                return Err(error).context("该主播剩余弹幕已停止，不自动重发");
            }
            accepted = true;
            force_room_check = false;
            remaining -= 1;
            // 末位主播的最后一条之后只需核对进度，仍受勋章池间隔约束。
            if last_host && remaining == 0 {
                self.sync_after_write(medal).await;
                return Ok(true);
            }
            if let Err(error) = self.delay(jitter(5000, 2001)).await {
                self.log(format!(
                    "{}：本条弹幕已被接口接受，剩余任务未继续",
                    crate::model::host_name(&medal.name)
                ));
                return Err(error);
            }
        }
    }
}
/// 基于当前纳秒值生成轻量间隔扰动，范围为 [base, base + span)，不用于安全随机数。
fn jitter(base: u64, span: u64) -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    base + u64::from(nanos) % span
}

/// 仅构造内存预览数据，不读取真实账号、缓存或提交任务请求。
pub fn preview_state() -> MedalState {
    let day = beijing_day(now());
    let medals = (0..6)
        .map(|i| Medal {
            anchor: 20001 + i,
            room: 10001 + i,
            room_title: format!("直播预览 · 第 {} 期", i + 1),
            name: [
                "星河放映厅",
                "午后音乐台",
                "游戏研究所",
                "猫咪观察室",
                "手作小铺",
                "周末杂谈",
            ][i as usize]
                .into(),
            medal_name: ["星河", "音符", "游戏", "猫爪", "手作", "周末"][i as usize].into(),
            level: 8 + i,
            intimacy: 120 + i * 50,
            next_intimacy: 1500,
            today_feed: if i % 2 == 0 { 100 } else { 0 },
            day_limit: 1500,
            live: Some(if i < 2 { 1 } else { 0 }),
            lit: Some(i % 3 != 0),
            free: Some(i * 10),
            wall_day: day,
            wearing: i == 0,
            task_day: day,
            tasks: Tasks {
                like: Some(Progress {
                    current: if i == 0 { 300 } else { 0 },
                    target: 300,
                    done: i == 0,
                }),
                watch: Some(Progress {
                    current: 5 + i,
                    target: 30,
                    done: false,
                }),
                danmaku: Some(Progress {
                    current: i % 3,
                    target: 3,
                    done: false,
                }),
            },
            ..Default::default()
        })
        .collect();
    MedalState {
        uid: 123456,
        account: "示例账号".into(),
        medals,
        selected: [20001, 20002].into_iter().collect(),
        refreshed_at: now(),
        status: "示例勋章墙 · 点赞与弹幕按钮在预览中禁用".into(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct AttemptDir(PathBuf);
    impl Drop for AttemptDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // 调用真实 Worker，但只允许连接本次测试的回环监听器，缓存和账号也只使用独享样本。
    fn automatic_fixture(
        responses: Vec<(&'static str, Value)>,
        before_reply: impl Fn() + Send + 'static,
    ) -> (Worker, AttemptDir, std::thread::JoinHandle<()>) {
        use std::io::Write;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "medal-attempt-{}-{}-{}",
            std::process::id(),
            now(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let dir = AttemptDir(path);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for (path, reply) in responses {
                let start = Instant::now();
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && start.elapsed() < Duration::from_secs(12) =>
                        {
                            std::thread::sleep(Duration::from_millis(5))
                        }
                        Err(error) => panic!("等待 {path} 失败：{error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let request = crate::test_http::request(&mut stream).unwrap();
                assert!(
                    request.lines().next().unwrap().contains(path),
                    "预期 {path}"
                );
                before_reply();
                let body = reply.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let mut row = Medal {
            anchor: 9,
            room: 8,
            live: Some(0),
            ..Default::default()
        };
        row.stream_times.last_offline = Some(now() - 3601);
        let day = beijing_day(now());
        let state = MedalState {
            uid: 7,
            auto_danmaku_enabled: true,
            auto_danmaku_offline_seconds: 60,
            last_message: "晚上好".into(),
            saved_selection: Some(Arc::new([9].into())),
            refreshed_at: now(),
            auto_danmaku_attempt_day: day - 1,
            auto_danmaku_attempted: [10].into(),
            medals: vec![row],
            ..Default::default()
        };
        let worker = Worker {
            batch_log: Default::default(),
            api: Api::new(
                "DedeUserID=7; bili_jct=fixture; buvid3=mock; buvid4=fixture".into(),
                stop.clone(),
            )
            .unwrap()
            .with_test_endpoint(endpoint),
            state: Arc::new(Mutex::new(state)),
            logs: Default::default(),
            stop,
            paused: Default::default(),
            wake: Default::default(),
            pause_epoch: Default::default(),
            day,
            cache_dir: dir.0.clone(),
            fast_steps: false,
            _test_cache: None,
        };
        (worker, dir, server)
    }

    fn auto_detail(current: u64) -> (&'static str, Value) {
        (
            "GetActivatedMedalInfo",
            json!({"code":0,"data":{"task_info":[{"jump_type":"sendDanmu","sub_title":format!("{current}/2")} ]}}),
        )
    }

    #[tokio::test]
    async fn auto_danmaku_reserves_once_before_two_posts_and_survives_restart() -> Result<()> {
        let room = || {
            (
                "getRoomInfoOld",
                json!({"code":0,"data":{"roomid":8,"liveStatus":0}}),
            )
        };
        let post = || ("POST /msg/send", json!({"code":0,"data":{}}));
        let (mut worker, _dir, server) = automatic_fixture(
            vec![
                auto_detail(0),
                room(),
                auto_detail(0),
                room(),
                post(),
                auto_detail(1),
                room(),
                post(),
                auto_detail(2),
            ],
            || {},
        );
        let row = worker.state.lock().unwrap().medals[0].clone();
        let (dir, day, epoch) = (
            worker.cache_dir.clone(),
            worker.day,
            worker.pause_epoch.clone(),
        );
        let first = AtomicBool::new(true);
        worker.api = worker.api.with_write_guard(Arc::new(move || {
            // 首次放行前已持久化。模拟瞬时暂停/恢复；重查及第二条都不能重占或覆盖第一份快照。
            let cache = load_cache(&dir, 7)?.context("首条弹幕前应已保存尝试记录")?;
            assert_eq!(cache.auto_danmaku_attempt_day, day);
            assert_eq!(cache.auto_danmaku_attempted, [9].into());
            assert_eq!(cache.medals[0].local_danmaku_day, None);
            if first.swap(false, Ordering::SeqCst) {
                epoch.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }));
        assert!(worker.send_checked(&row, "晚上好", true, Some(60)).await?);
        server.join().unwrap();
        {
            let mut state = worker.state.lock().unwrap();
            assert_eq!((state.stats.sent, state.stats.accepted), (2, 2));
            *state = MedalState::default(); // 不经批末 save_batch，模拟进程中断后仅有预占快照。
        }
        worker.restore_cache(7);
        assert!(!worker.reserve_auto_danmaku(9)?);
        let mut state = worker.state.lock().unwrap();
        state.medals[0].live = Some(0);
        assert!(state.auto_danmaku_plan(day, now()).is_none());
        assert!(state.auto_danmaku_plan(day + 1, now() + 86400).is_some());
        Ok(())
    }

    #[tokio::test]
    async fn auto_danmaku_cannot_post_if_attempt_save_fails() {
        let (mut worker, dir, server) = automatic_fixture(vec![auto_detail(0)], || {});
        worker.cache_dir = dir.0.join("not-a-directory");
        fs::write(&worker.cache_dir, b"fixture").unwrap();
        let row = worker.state.lock().unwrap().medals[0].clone();
        let error = worker
            .send_checked(&row, "晚上好", true, Some(60))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("尝试记录保存失败"));
        assert_eq!(worker.state.lock().unwrap().stats.sent, 0);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn identity_result_waits_while_paused_and_stop_wins() {
        let paused = Arc::new(AtomicBool::new(false));
        let signal = paused.clone();
        let seen = Arc::new(tokio::sync::Notify::new());
        let replied = seen.clone();
        let (mut worker, _dir, server) = automatic_fixture(
            vec![(
                "/x/web-interface/nav",
                json!({"code":0,"data":{"mid":7,"isLogin":true,"uname":"测试"}}),
            )],
            move || {
                signal.store(true, Ordering::SeqCst);
                replied.notify_one();
            },
        );
        worker.paused = paused;
        let (state, stop, wake) = (
            worker.state.clone(),
            worker.stop.clone(),
            worker.wake.clone(),
        );
        let run = worker.run(Action::Like, 7, [9].into());
        tokio::pin!(run);
        tokio::select! {
            result = &mut run => panic!("暂停期间提前结束：{result:?}"),
            seen = tokio::time::timeout(Duration::from_secs(10), seen.notified()) => seen.unwrap(),
        }
        assert!(tokio::time::timeout(Duration::from_millis(500), &mut run)
            .await
            .is_err());
        server.join().unwrap();
        assert!(state.lock().unwrap().account.is_empty());
        stop.store(true, Ordering::SeqCst);
        wake.notify_one();
        assert!(run.await.is_err());
        assert!(state.lock().unwrap().account.is_empty());
    }

    #[test]
    fn controls_close_on_terminal_phase_or_readonly_final_save_before_thread_reap() {
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let mut runner = MedalRunner {
            batch_log: Default::default(),
            stop: Default::default(),
            paused: Default::default(),
            pause_epoch: Default::default(),
            wake: Default::default(),
            thread: Some(std::thread::spawn(move || {
                let _ = wait.recv_timeout(Duration::from_secs(5));
            })),
        };
        let mut state = MedalState {
            running: true,
            ..Default::default()
        };
        state.batch_timer.start(Instant::now());
        state.begin_task(&Action::Like);
        assert!(runner.can_control(&state));
        for phase in [TaskPhase::Completed, TaskPhase::Failed, TaskPhase::Stopped] {
            state.set_task_phase(phase);
            assert!(!runner.can_control(&state));
        }
        state.task = None;
        assert!(runner.can_control(&state));
        state.batch_timer.finish(Instant::now());
        assert!(!runner.can_control(&state));
        state.running = false;
        done.send(()).unwrap();
        runner.thread.take().unwrap().join().unwrap();
        assert!(!runner.can_control(&state));
    }

    #[test]
    fn danmaku_plan_requires_complete_official_queue_evidence() {
        let row = |missing| Medal {
            room: 8,
            task_day: 7,
            detail_verified: true,
            tasks: Tasks {
                danmaku: Some(Progress {
                    current: 0,
                    target: missing,
                    done: false,
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(danmaku_plan(&[row(2), row(3)], 7), (5, 0));
        assert_eq!(danmaku_plan(&[], 7), (0, 0));
        assert_eq!(danmaku_plan(&[row(2), Medal::default()], 7), (2, 1));
        assert_eq!(danmaku_plan(&[row(21)], 7), (0, 1));
        assert_eq!(danmaku_plan(&[row(2)], 8), (0, 1));
        assert_eq!(danmaku_plan(&[Medal { room: 0, ..row(2) }], 7), (0, 1));
        assert_eq!(
            danmaku_plan(
                &[Medal {
                    local_danmaku_day: Some(7),
                    ..row(2)
                }],
                7
            ),
            (0, 1)
        );
    }

    #[test]
    fn danmaku_notification_counts_attempts_without_changing_host_stats() {
        let mut state = MedalState::default();
        state.begin_task(&Action::Danmaku("测试".into()));
        state.stats.write_kind = "弹幕";
        state.stats.total = 2;
        state.stats.done = 1;
        state.task.as_mut().unwrap().total = Some(5);
        for sent in 0..=5 {
            state.stats.sent = sent;
            state.sync_task(None);
            let task = state.task_progress().unwrap();
            assert_eq!((task.done, task.total), (sent as u64, Some(5)));
            assert_eq!((state.stats.done, state.stats.total), (1, 2));
        }
        state.task.as_mut().unwrap().total = None;
        state.sync_task(Some(TaskPhase::Stopped));
        assert_eq!(state.task_progress().unwrap().total, None);
    }

    #[tokio::test]
    async fn danmaku_write_outcomes_publish_attempts_and_prewrite_skip_does_not() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let start = Instant::now();
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && start.elapsed() < Duration::from_secs(10) =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            // Windows 接受的连接可能继承非阻塞模式；同步读取要等到请求到达或超时。
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = crate::test_http::request(&mut stream).unwrap();
            assert_eq!(
                request.lines().next(),
                Some("POST /msg/send?web_location=0.0 HTTP/1.1")
            );
            let body = r#"{"code":-400,"message":"rejected","data":{}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            batch_log: Default::default(),
            api: Api::new(
                "DedeUserID=7; bili_jct=fixture; buvid3=fixture; buvid4=fixture".into(),
                stop.clone(),
            )
            .unwrap()
            .with_test_endpoint(endpoint),
            state: Arc::new(Mutex::new(MedalState::default())),
            logs: Arc::new(Mutex::new(Default::default())),
            stop,
            paused: Default::default(),
            wake: Default::default(),
            pause_epoch: Default::default(),
            day: beijing_day(now()),
            cache_dir: std::env::temp_dir(),
            fast_steps: false,
            _test_cache: None,
        };
        {
            let mut state = worker.state.lock().unwrap();
            state.begin_task(&Action::Danmaku("测试".into()));
            state.stats.total = 2;
            state.task.as_mut().unwrap().total = Some(5);
        }
        assert!(!worker
            .send(
                &Medal {
                    live: Some(1),
                    ..Default::default()
                },
                "测试",
                true
            )
            .await
            .unwrap());
        assert_eq!(
            worker.state.lock().unwrap().task_progress().unwrap().done,
            0
        );
        let rejected = worker.api.medal_danmaku(8, "测试").await;
        server.join().unwrap();
        assert!(rejected
            .as_ref()
            .unwrap_err()
            .is::<crate::api::MedalRejected>());
        worker.count_write(9, &rejected, true);
        assert_eq!(
            worker.state.lock().unwrap().task_progress().unwrap().done,
            1
        );
        worker.count_write(9, &Err(anyhow::anyhow!("response unknown")), true);
        assert_eq!(
            worker.state.lock().unwrap().task_progress().unwrap().done,
            2
        );
        worker.count_write(9, &Ok(()), true);
        let state = worker.state.lock().unwrap();
        assert_eq!(
            (state.stats.sent, state.stats.accepted, state.stats.rejected),
            (3, 1, 1)
        );
        assert_eq!((state.stats.done, state.stats.total), (0, 2));
        let task = state.task_progress().unwrap();
        assert_eq!((task.done, task.total), (3, Some(5)));
    }
    #[test]
    fn task_progress_is_explicit_for_like_and_danmaku_and_none_for_readonly() {
        let mut state = MedalState::default();
        state.begin_task(&Action::Like);
        let first = state.task_progress().expect("点赞应有通知任务");
        assert_eq!(first.kind, TaskKind::Like);
        assert_eq!(first.phase, TaskPhase::Preparing);
        assert_eq!(first.total, None);
        assert_eq!(first.done, 0);

        state.stats.write_kind = "点赞";
        state.stats.total = 5;
        state.stats.done = 2;
        state.status = "批量点赞 已处理 2 位主播".into();
        state.sync_task(Some(TaskPhase::Running));
        let running = state.task_progress().unwrap();
        assert_eq!(running.batch_id, first.batch_id);
        assert_eq!((running.done, running.total), (2, Some(5)));
        assert_eq!(running.phase, TaskPhase::Running);

        state.set_task_phase(TaskPhase::Paused);
        assert_eq!(state.task_progress().unwrap().phase, TaskPhase::Paused);
        state.set_task_phase(TaskPhase::Stopped);
        assert_eq!(state.task_progress().unwrap().phase, TaskPhase::Stopped);

        state.begin_task(&Action::Danmaku("晚上好".into()));
        let second = state.task_progress().unwrap();
        assert_eq!(second.kind, TaskKind::Danmaku);
        assert_ne!(
            second.batch_id, first.batch_id,
            "下一批不能复用上一批稳定身份"
        );
        assert_eq!(second.kind, TaskKind::Danmaku);

        let mut readonly = MedalState::default();
        readonly.begin_task(&Action::Refresh);
        assert!(readonly.task_progress().is_none());
        readonly.begin_task(&Action::Enter);
        assert!(readonly.task_progress().is_none());
        readonly.begin_task(&Action::Progress);
        assert!(readonly.task_progress().is_none());
    }

    #[test]
    fn task_progress_uses_host_count_even_when_done_exceeds_total() {
        let mut state = MedalState::default();
        state.begin_task(&Action::LikeSaved);
        state.stats.write_kind = "点赞";
        state.stats.total = 1;
        state.stats.done = 3;
        state.status = "批量点赞 已处理 3 位主播".into();
        state.sync_task(Some(TaskPhase::Running));
        let task = state.task_progress().unwrap();
        assert_eq!((task.done, task.total), (3, Some(1)));
        assert!(
            task.status.contains("主播"),
            "任务文案需明确按主播进度而非写入次数"
        );
    }
    #[test]
    fn task_finish_phase_keeps_cooldown_early_stop_explicit() {
        assert_eq!(task_finish_phase(true, false, 30, 1, 3), TaskPhase::Stopped);
        assert_eq!(
            task_finish_phase(true, false, 30, 3, 3),
            TaskPhase::Completed
        );
        assert_eq!(
            task_finish_phase(true, false, 0, 3, 3),
            TaskPhase::Completed
        );
        assert_eq!(task_finish_phase(false, false, 0, 1, 3), TaskPhase::Failed);
        assert_eq!(task_finish_phase(false, true, 0, 1, 3), TaskPhase::Stopped);
    }

    #[test]
    fn readonly_batch_clears_previous_completed_task() {
        let mut state = MedalState::default();
        state.begin_task(&Action::Like);
        state.sync_task(Some(TaskPhase::Completed));
        assert!(state.task_progress().is_some());
        // start_batch 对非任务动作清空旧任务；等价验证状态层可显式清理。
        state.task = None;
        assert!(state.task_progress().is_none());
        state.begin_task(&Action::Progress);
        assert!(state.task_progress().is_none());
    }
    // 同时覆盖超额完成、极大目标和提前标记完成，防止无符号运算溢出后算出额外点击数。
    #[test]
    fn like_clicks_follow_remaining_progress_with_a_single_post_limit() {
        for (current, target, clicks) in [
            (0, 10, 300),
            (5, 10, 150),
            (0, 5, 150),
            (3, 5, 60),
            (9, 10, 30),
            (5, 5, 0),
            (11, 10, 0),
            (0, 300, 300),
            (0, u64::MAX, 300),
        ] {
            assert_eq!(
                Progress {
                    current,
                    target,
                    done: false
                }
                .like_clicks(),
                clicks,
                "{current}/{target}"
            );
        }
        assert_eq!(
            Progress {
                current: 5,
                target: 10,
                done: true
            }
            .like_clicks(),
            0
        );
    }
    #[test]
    fn task_progress_accepts_flags_numbers_and_missing_titles() {
        // 防止标题文案影响斜杠进度解析；观看达标、仅完成标记和未知任务类型分别保留各自语义。
        let tasks = parse_tasks(&json!({"task_info":[
            {"jump_type":"like","sub_title":"已点赞 120 / 300 次","is_done":0},
            {"jump_type":"watchLive","sub_title":"30/30","is_done":false},
            {"jump_type":"sendDanmu","is_done":"1"}, {"jump_type":"gift","sub_title":"0/1"}]}))
        .unwrap();
        assert_eq!(
            tasks.like,
            Some(Progress {
                current: 120,
                target: 300,
                done: false
            })
        );
        assert!(tasks.watch.unwrap().done);
        assert!(tasks.danmaku.unwrap().done);
        assert!(parse_tasks(&json!({})).is_err());
    }
    #[test]
    fn wall_is_deduplicated_and_unknown_live_stays_unknown() {
        // 墙重复项按主播去重，缺状态仍未知；旧版序列化对象缺头像字段时保持可读。
        let row = json!({"medal_info":{"target_id":"12","medal_name":"测试","level":7},"link":"https://live.bilibili.com/456?x=1","live_status":"1","target_icon":"//i0.hdslb.com/bfs/face/sample.jpg"});
        let rows = parse_wall(&json!({"list":[row.clone(),row,{"target_id":13}]}), 99).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].room, 456);
        assert_eq!(rows[0].live, Some(1));
        assert_eq!(rows[1].live, None);
        assert_eq!(rows[0].avatar_url, "//i0.hdslb.com/bfs/face/sample.jpg");
        assert!(serde_json::from_str::<Medal>(r#"{"anchor":12}"#)
            .unwrap()
            .avatar_url
            .is_empty());
        assert!(parse_wall(&json!({"list":[{}]}), 99).is_err());
    }
    // 新一天首次读到更大的储存值仍无法证明增量属于今天。当天直接返回的获得量则可独立确认。
    #[test]
    fn feed_requires_same_day_evidence_and_light_can_turn_off() {
        let mut row = Medal::default();
        row.apply_detail(
            &json!({"task_info":[],"free_intimacy":40,"is_lighted":1}),
            10,
        )
        .unwrap();
        assert!(!row.got_feed_today(10));
        assert_eq!(row.lit, Some(true));
        row.apply_detail(&json!({"task_info":[],"free_intimacy":45}), 10)
            .unwrap();
        assert!(row.got_feed_today(10));
        assert!(!row.got_feed_today(11));
        row.apply_detail(
            &json!({"task_info":[],"free_intimacy":60,"is_lighted":0,"light_source":0}),
            11,
        )
        .unwrap();
        assert!(!row.got_feed_today(11));
        assert_eq!(row.lit, Some(false));
        row.apply_detail(&json!({"task_info":[],"today_feed":1}), 11)
            .unwrap();
        assert!(row.got_feed_today(11));
    }
    #[test]
    fn detail_updates_rewards_without_guessing_levels_or_carrying_yesterday() {
        // 升级必须同时具备新等级的分子和分母；昨日累计不带入今日，字段缺失也不能拼接跨等级进度。
        let mut row = Medal {
            level: 7,
            intimacy: 99,
            next_intimacy: 100,
            today_feed: 900,
            wall_day: 10,
            ..Default::default()
        };
        row.apply_detail(
            &json!({"task_info":[],"intimacy":"100","today_feed":"1","day_limit":"20000"}),
            11,
        )
        .unwrap();
        assert_eq!(
            (row.today_feed, row.day_limit, row.wall_day),
            (1, 20000, 11)
        );
        assert_eq!((row.level, row.intimacy, row.next_intimacy), (7, 100, 100));
        row.apply_detail(
            &json!({"task_info":[],"medal_info":{"level":8,"intimacy":0}}),
            11,
        )
        .unwrap();
        assert_eq!((row.level, row.intimacy, row.next_intimacy), (7, 100, 100));
        row.apply_detail(
            &json!({"task_info":[],"medal_info":{"level":8,"intimacy":0,"next_intimacy":150}}),
            11,
        )
        .unwrap();
        assert_eq!((row.level, row.intimacy, row.next_intimacy), (8, 0, 150));
        assert_eq!(row.today_feed, 1);
        assert!(!row.got_feed_today(12));
    }
    // 协调世界时 16 点恰好是北京时间次日零点，用相邻两秒锁定日期切换边界。
    #[test]
    fn beijing_midnight_ignores_system_timezone() {
        assert_eq!(beijing_day(57599), 0);
        assert_eq!(beijing_day(57600), 1);
    }
    #[test]
    fn message_limits_and_filtering() {
        // 固定中文长度、空白和控制字符边界，并核对预览数据也遵守同一筛选条件。
        assert!(validate_message("晚上好").is_ok());
        assert!(validate_message("  ").is_err());
        assert!(validate_message(&"字".repeat(21)).is_err());
        assert!(validate_message("a\nb").is_err());
        let state = preview_state();
        assert!(Filter::Selected.matches(&state.medals[0], &state.selected, beijing_day(now())));
        assert!(!Filter::Live.matches(&state.medals[2], &state.selected, beijing_day(now())));
    }
    #[test]
    fn paused_delay_stops_and_cannot_send() {
        // 暂停状态下短延时也不能完成；停止后 ready 必须失败，避免暂停中的批次恢复时继续写入。
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let stop = Arc::new(AtomicBool::new(false));
            let paused = Arc::new(AtomicBool::new(true));
            let worker = Worker {
                batch_log: Default::default(),
                api: Api::new(String::new(), stop.clone()).unwrap(),
                state: Arc::new(Mutex::new(MedalState::default())),
                logs: Arc::new(Mutex::new(Default::default())),
                stop: stop.clone(),
                paused,
                wake: Default::default(),
                pause_epoch: Default::default(),
                day: beijing_day(now()),
                cache_dir: std::env::temp_dir(),
                fast_steps: false,
                _test_cache: None,
            };
            assert!(
                tokio::time::timeout(Duration::from_millis(100), worker.delay(10))
                    .await
                    .is_err()
            );
            stop.store(true, Ordering::Relaxed);
            assert!(worker.ready().await.is_err());
        });
    }
}
#[cfg(test)]
#[path = "stream_time_tests.rs"]
mod stream_time_tests;
#[cfg(test)]
#[path = "medal_worker_tests.rs"]
mod worker_tests;
