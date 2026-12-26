//! 房间监控、抽奖发现、参与写入及结果补查的后台调度。
//!
//! `Runner` 在后台线程恢复账本、验证账号，再并行驱动两个循环。`monitor_rooms` 调度只读
//! 查询和弹幕连接，将活动与结果分开入队。`process_work` 独占账本，串行复核条件和提交写入。
//! 房间代次隔离删除后重加的旧任务，连接代次隔离重连后的旧事件。历史结果仍按账号和场次核对。
//! 停止时可取消只读任务。已开始的参与提交会继续等到响应完成或请求报错，再按结果更新账本。
use crate::{api::{Api,CooldownActive,LIVE,LocalCancellation,MAIN,num,text},ledger::{Ledger,LedgerEntry,Record,SUBMITTED_STATUSES},model::{Config,RoomSnapshot,Shared,now},policy};
use crate::logging::LogEvent;
use crate::{medal::SharedMedals,red_scope::Decision,ui_layout::RoomLabel};
use std::collections::BTreeMap;
use crate::lottery_result::{self, Change};
use anyhow::{ensure,Context,Result};
use serde_json::{Value,json};
use std::{collections::{HashMap,HashSet},sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}},time::Duration};
use tokio::{sync::mpsc,task::JoinSet};
#[path = "room_socket.rs"]
mod room_socket;
#[path = "connectivity.rs"]
mod connectivity;
#[path="award_history.rs"]
mod award_history;
#[path="lottery_timing.rs"]
mod timing;
#[path="auto_unfollow.rs"]
mod auto_unfollow;
use room_socket::{SocketEvent, SocketRetry};

// 状态按规范号共享。房间轮询和参与复核分别收包，较早的响应不能在稍后出队时覆盖新观测。
#[derive(Clone,Copy)]
struct ConfirmedLive {live:u64,received:std::time::Instant}

/// 同一版本的快照共享配置和房间代次表，取出快照后即可释放锁再等待网络。
/// 发布新版本时保留原有唤醒器，使持有旧快照的调度循环也能及时获知设置变化。
#[derive(Clone)]
struct RuntimeState {config:Arc<Config>,room_generations:Arc<HashMap<u64,u64>>,room_identities:Arc<HashMap<u64,(u64,u64)>>,
    red_uid:u64,red_wall:SharedMedals,red_groups:Arc<BTreeMap<u64,RoomLabel>>,
    safety:connectivity::Safety,
    room_live:Arc<HashMap<u64,ConfirmedLive>>,next_generation:u64,revision:u64,wake:Arc<tokio::sync::Notify>}
impl RuntimeState {
    fn new(config:Config)->Self {
        let mut state=Self{config:Arc::new(config),room_generations:Arc::new(HashMap::new()),room_identities:Default::default(),
            red_uid:0,red_wall:Default::default(),red_groups:Default::default(),
            safety:Default::default(),room_live:Default::default(),next_generation:0,revision:0,wake:Default::default()};
        state.update_generations();state
    }
    // 存活房间保留代次，新增房间分配新代次；移除后重加不能复用旧请求身份。
    fn update_generations(&mut self) {
        let sources=self.config.rooms.iter().copied().collect::<HashSet<_>>();
        let generations=Arc::make_mut(&mut self.room_generations);
        generations.retain(|source,_|sources.contains(source));
        Arc::make_mut(&mut self.room_identities).retain(|source,_|sources.contains(source));
        for source in &self.config.rooms {
            if !generations.contains_key(source) {self.next_generation+=1;generations.insert(*source,self.next_generation);}
        }
        self.prune_live();
    }
    fn prune_live(&mut self) {
        let active=self.room_identities.values().map(|&(id,_)|id).collect::<HashSet<_>>();
        Arc::make_mut(&mut self.room_live).retain(|id,_|active.contains(id));
    }
    fn live_allows(&self,id:u64,snapshot:Option<u64>,red:bool)->bool {
        (red&&self.offline_red)||self.room_live.get(&id).map(|s|s.live).or(snapshot).is_none_or(|live|live==1)
    }
}
impl std::ops::Deref for RuntimeState {type Target=Config;fn deref(&self)->&Config {&self.config}}
#[cfg(test)]
impl std::ops::DerefMut for RuntimeState {fn deref_mut(&mut self)->&mut Config {Arc::make_mut(&mut self.config)}}
type RuntimeConfig = Arc<Mutex<RuntimeState>>;
fn runtime_config(config:Config)->RuntimeConfig {Arc::new(Mutex::new(RuntimeState::new(config)))}
/// 界面持有的监控句柄。`stop` 只请求停止，`finished` 供界面检查进度，释放句柄时等待线程退出。
pub struct Runner {stop:Arc<AtomicBool>,thread:Option<std::thread::JoinHandle<()>>,config:RuntimeConfig,view:Shared,api:Api,manual:mpsc::Sender<ManualJoin>}
// 手动和定时参与共用请求结构。只携带账本键、来源代次和原开奖时间，执行时重新获取活动条件。
struct ManualJoin {key:ResultKey, source:u64, generation:u64, end:u64}
impl Runner {
    /// 成功返回表示监控线程已创建。账本准备和登录检查在后台完成，界面通过共享视图获知结果。
    pub fn start(mut config:Config,api:Api,view:Shared,recovered:Option<Ledger>,wall:SharedMedals,labels:&BTreeMap<u64,RoomLabel>)->Result<Self>{
        // 在创建线程前验证配置，避免无效设置被发布到共享视图。
        config.validate()?;
        let config=runtime_config(config);
        {let mut state=config.lock().unwrap();state.red_wall=wall;state.red_groups=Arc::new(labels.clone());}
        let initial=config.lock().unwrap().config.clone();
        {
            let mut state=view.lock().unwrap();
            state.configure_logs(initial.clone());
            state.connections=Default::default();
            state.connections_revision=state.connections_revision.wrapping_add(1);
        }
        let runtime_config=config.clone();let runtime_view=view.clone();
        let stop=Arc::new(AtomicBool::new(false));
        let api=api.with_stop(stop.clone())?.with_logs(view.clone());
        api.set_request_gap_ms(config.lock().unwrap().request_gap_ms);
        let runner_api=api.clone();
        let login_state=api.clone();
        let (manual,requests)=mpsc::channel(8);
        let flag=stop.clone();
        let thread=std::thread::Builder::new().name("bili-monitor".into()).spawn(move||{
            let result=(|| -> Result<()> {
                // 先核验并维护账本，失败时直接退出，避免在缺少防重记录的情况下启动网络工作。
                let mut ledger=Ledger::prepare(&crate::store::dir(),&initial,recovered,true).context("参与记录校验失败，已阻止启动监控")?;
                ledger.attach_view(runtime_view.clone());
                ledger.reconcile_logged_draws(&runtime_view).context("恢复已保存的开奖名单状态失败")?;
                if flag.load(Ordering::Relaxed) {return Ok(());}
                event_log(&runtime_view,LogEvent::Monitor,"账本已确认，正在验证账号并连接房间");
                run_background(run(runtime_config.clone(),api,ledger,flag.clone(),runtime_view.clone(),requests))
            })();
            let final_config=runtime_config.lock().unwrap().clone();let stop_requested=flag.load(Ordering::Relaxed);
            let mut v=runtime_view.lock().unwrap();v.running=false;v.revision+=1;
            if let Err(e)=result{
                let log_id = v.log_with_id(format!("已停止：{e:#}"));
                // 确认失效时由账号页统一派发可直接重新登录的提醒。
                if !stop_requested && !login_state.expired() {
                    crate::notification::enqueue(&mut v,&final_config,crate::notification::Kind::Stopped(log_id),"监控异常停止","请打开助手查看运行日志并检查账号或网络");
                }
            }else{v.event(LogEvent::Monitor,"监控已停止");}
        }).context("创建监控线程失败")?;
        Ok(Self{stop,thread:Some(thread),config,view,api:runner_api,manual})
    }
    /// 根据已确认状态的房间快照提交一次手动请求。队列满时立即返回错误，界面无需等后台腾出容量。
    /// 入队后记录和房间仍可能变化，实际参与前由 `refresh_join` 重新核实。
    pub fn join_once(&self,row:&Record)->Result<()> {
        ensure!(!self.stop.load(Ordering::Relaxed)&&row.end>now()&&matches!(row.status.as_str(),"found"|"skipped"),"活动已结束或不可重复参与");
        let cfg=self.config.lock().unwrap().clone();
        ensure!(cfg.safety.ready(),"等待网络或监控调度恢复，请稍后再试");
        let view=self.view.lock().unwrap();
        ensure!(view.running,"请先启动监控并等待账号验证");
        let source=view.rooms.iter().find(|r|r.id==row.room&&r.live.is_some()&&cfg.room_generations.contains_key(&r.source)).context("请先监控这个房间并等待状态确认")?.source;
        self.manual.try_send(ManualJoin{key:result_key(row),source,generation:cfg.room_generations[&source],end:row.end}).map_err(|_|anyhow::anyhow!("参与队列已满或监控已停止"))
    }
    pub fn update_red_groups(&self, labels:&BTreeMap<u64,RoomLabel>) {
        self.config.lock().unwrap().red_groups=Arc::new(labels.clone());
    }
    /// 先验证并发布配置，再更新监控请求间隔和视图日志设置。现有线程继续工作。
    pub fn update_config(&self,config:Config)->Result<()> {
        publish_config(&self.config,config)?;
        let current=self.config.lock().unwrap().config.clone();
        self.api.set_request_gap_ms(current.request_gap_ms);
        self.view.lock().unwrap().configure_logs(current);
        Ok(())
    }
    // 原子标志供两个循环和请求检查，额外唤醒房间调度器，避免空闲时等到下一次定时扫描。
    pub fn stop(&self){
        self.stop.store(true,Ordering::Relaxed);
        if let Ok(state)=self.config.lock() {state.wake.notify_one();}
    }
    pub fn finished(&self)->bool{self.thread.as_ref().is_none_or(|t|t.is_finished())}
}
impl Drop for Runner {fn drop(&mut self){self.stop();if let Some(t)=self.thread.take(){let _=t.join();}}}
fn run_background(future:impl std::future::Future<Output=Result<()>>)->Result<()> {
    let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(4).enable_all().build()?;
    let result=rt.block_on(future);
    // 业务任务已经返回，已发送请求的回执处理与账本写入都在前面的等待范围内。
    // 取消后的 DNS 查询仍可能阻塞系统线程；限制运行时清理等待，避免界面一直停在退出中。
    // 该超时不强制终止已启动的系统阻塞操作，也不缩短前面的业务完成等待。
    rt.shutdown_timeout(Duration::from_secs(1));
    result
}
fn log(view:&Shared,s:impl AsRef<str>){view.lock().unwrap().log(s);}
fn event_log(view:&Shared,event:LogEvent,message:impl AsRef<str>) {
    view.lock().unwrap().event(event,message);
}
fn room_message(view:&Shared,room:u64,name:&str,detail:impl std::fmt::Display)->String {
    let host=if name.trim().is_empty() {crate::model::host_label(view.lock().unwrap().room_host(room))}
        else {crate::model::host_label(name)};
    format!("{host} · {detail}")
}
// 通知直接展示真实昵称；日志仍使用 room_message 的主播标签，不对昵称做前缀剥离。
fn room_notice_message(view:&Shared,room:u64,name:&str,detail:impl std::fmt::Display)->String {
    if name.trim().is_empty() {
        format!("{} · {detail}",crate::model::host_name(view.lock().unwrap().room_host(room)))
    } else {
        format!("{} · {detail}",crate::model::host_name(name))
    }
}
fn room_log(view:&Shared,event:LogEvent,room:u64,name:&str,detail:impl std::fmt::Display) {
    let message=room_message(view,room,name,detail);
    view.lock().unwrap().room_event(event,room,&message);
}
// 同一房间队列繁忙提醒最多每分钟一次，避免红包弹幕高峰把日志刷满；换房或重启后重新计时。
fn busy_warning_due(busy:&mut HashMap<u64,u64>,room:u64,time:u64)->bool {
    if busy.get(&room).is_none_or(|last|time.saturating_sub(*last)>=60) {
        busy.insert(room,time);true
    }else{false}
}
// 日志只关心状态和原因。轮询更新时间或补齐活动资料时仍可保存记录，无需反复提示同一原因。
fn changed_skip(previous:Option<&Record>,row:&Record)->bool {
    previous.is_none_or(|old|old.status!=row.status||old.detail!=row.detail)
}
fn skip_row(ledger:&mut LedgerEntry<'_>,view:&Shared,row:Record,previous:Option<&Record>,reason:anyhow::Error)->Result<()> {
    skip_row_event(ledger,view,row,previous,format!("{reason:#}"),skip_event(&reason))
}
fn policy_event(reason:policy::Rejection)->LogEvent {if reason.is_condition(){LogEvent::Skipped}else{LogEvent::Always}}
// 只有明确的普通条件或本地取消原因可隐藏，任何未分类异常都保持可见。
fn skip_event(reason:&anyhow::Error)->LogEvent {
    if reason.is::<LocalCancellation>() {return LogEvent::Skipped;}
    reason.downcast_ref::<policy::Rejection>().copied().map_or(LogEvent::Always,policy_event)
}
fn skip_row_event(ledger:&mut LedgerEntry<'_>,view:&Shared,mut row:Record,previous:Option<&Record>,detail:String,event:LogEvent)->Result<()> {
    row.status="skipped".into();row.detail=detail;
    if changed_skip(previous,&row) {room_log(view,event,row.room,&row.info.host,format_args!("跳过抽奖 {} · {}",row.id,row.detail));}
    ledger.put(row)
}
use crate::ledger::RecordId as ResultKey;
fn result_key(row:&Record)->ResultKey { ResultKey::new(row) }

// 每个补查任务单独记录发送时刻，排队期间通过闭包查看最新开关。
fn result_api(api:&Api,config:&RuntimeConfig)->Api {
    let config=config.clone();
    api.clone().for_result_check(move||config.lock().unwrap().result_check_enabled)
}

// 只有进入发送阶段的查询才消耗退避机会，包括已发出但响应失败的查询。
async fn query_result(api:Api,row:Record)->(Record,Option<u64>,Result<Value>) {
    let api=api.before(row.result_deadline());
    let response=if row.kind=="anchor" {api.anchor_check(row.room).await}
        else{api.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners",&[("lot_id",row.id.to_string()),("write_off_only","false".into())]).await};
    (row,api.result_sent_at(),response)
}

/// 待查下标只在同一账号、同一版账本快照内有效。每条记录的发送时间和退避进度按活动键保存，
/// 即使历史裁剪改变了列表位置，留下的活动仍能沿用各自的进度。
#[derive(Default)]
struct ResultSchedule {
    due:HashMap<ResultKey,u64>,last:HashMap<ResultKey,u64>,settings:Option<(bool,u64,bool)>,
    attempts:HashMap<ResultKey,usize>,replaced:HashSet<ResultKey>,
    indexed:Option<(u64,u64)>,pending:Vec<usize>,
}
impl ResultSchedule {
    // 重新启用或切换退避模式时清除等待期限和次数，保留上次发送时间用于比较先后。
    // 固定间隔调整后按上次发送时刻重算，已等待的部分仍计入新间隔。
    fn update(&mut self,cfg:&Config) {
        let settings=(cfg.result_check_enabled,cfg.result_check_seconds,cfg.result_backoff);
        if self.settings!=Some(settings) {
            if self.settings.is_some_and(|(enabled,_,backoff)|(!enabled&&settings.0)||backoff!=settings.2) {self.due.clear();self.attempts.clear();}
            else if !cfg.result_backoff {for (key,due) in &mut self.due {if let Some(last)=self.last.get(key){*due=last.saturating_add(settings.1);}}}
            self.settings=Some(settings);
        }
    }
    // 只在开奖当秒起、补查截止秒之前查询。天选一旦确认换场，原场次继续等待历史或推送证据。
    fn ready(&self,cfg:&Config,row:&Record,time:u64)->bool {
        cfg.result_check_enabled&&row.end>0&&row.end<=time&&row.awaiting_result()&&!row.result_expired(time)&&!self.replaced.contains(&result_key(row))&&!self.due.get(&result_key(row)).is_some_and(|due|*due>time)
    }
    fn started(&mut self,row:&Record,time:u64,seconds:u64){
        let key=result_key(row);
        let delay=if self.settings.is_some_and(|s|s.2) {
            // 前两档短间隔只适用于开奖后首分钟。更晚恢复的记录从至少 60 秒起步，最后停在一小时一档。
            let n=self.attempts.entry(key).or_default();
            let index=if time.saturating_sub(row.end)<60 {*n} else {(*n).max(2)};
            *n=(index+1).min(7);
            [3,9,60,120,300,600,1800,3600][index]
        }else{seconds};
        self.last.insert(key,time);self.due.insert(key,time.saturating_add(delay));
    }
    fn next(&mut self,cfg:&Config,view:&crate::model::View,uid:u64,time:u64)->Option<Record>{
        let version=(uid,view.records_revision);
        let rows=&view.records;
        // 建索引时保留尚未开奖的待确认记录。即使账本版本不变，也会在每次选取时重新检查时间。
        if self.indexed!=Some(version) {
            self.pending.clear();
            self.pending.extend(rows.iter().enumerate().filter_map(|(index,row)|{
                (row.uid==uid&&matches!(row.kind.as_str(),"red"|"anchor")&&row.awaiting_result()&&!row.result_expired(time)).then_some(index)
            }));
            if !self.last.is_empty() {
                let keys=self.pending.iter().map(|&i|result_key(&rows[i])).collect::<HashSet<_>>();
                self.last.retain(|key,_|keys.contains(key));self.due.retain(|key,_|keys.contains(key));
                self.attempts.retain(|key,_|keys.contains(key));self.replaced.retain(|key|keys.contains(key));
            }
            self.indexed=Some(version);
        }
        if !cfg.result_check_enabled {return None;}
        // 从未查询的记录优先，其次按上次发送时间从早到晚，时间相同时再看开奖时间和活动编号。
        self.pending.iter().map(|&i|&rows[i]).filter(|row|self.ready(cfg,row,time))
            .min_by_key(|r|(self.last.get(&result_key(r)).copied().unwrap_or(0),r.end,r.id)).cloned()
    }
}
fn publish_config(shared:&RuntimeConfig,mut config:Config)->Result<()> {
    config.validate()?;
    let mut current=shared.lock().unwrap();
    // 发布时就使已移除房间的旧身份失效；即便下次监控轮询前重加，也不会重新接纳旧任务。
    current.config=Arc::new(config);current.update_generations();current.revision+=1;
    current.wake.notify_one();Ok(())
}
/// 通用过滤顺序固定为自动参与开关、开奖时间、剩余门槛、排除词、仅参与词。
fn participation_block(cfg:&Config,kind:&str,title:&str,end:u64,time:u64)->Option<&'static str> {
    if !(if kind=="anchor"{cfg.auto_anchor}else{cfg.auto_red}) {return Some(crate::ledger::MONITOR_ONLY);}
    filter_block(cfg,title,end,time)
}
// 剩余时间恰好达到门槛时仍可参与。排除词优先，非空的仅参与词列表中命中任一项即可。
fn filter_block(cfg:&Config,title:&str,end:u64,time:u64)->Option<&'static str> {
    if end<=time {return Some("已结束或结束时间未知");}
    if end.saturating_sub(time)<cfg.min_remaining_seconds {return Some("剩余时间低于参与门槛");}
    if keyword_parts(&cfg.exclude_keywords).any(|s|title.contains(s)) {return Some("奖品名称命中排除关键词");}
    let mut required=keyword_parts(&cfg.include_keywords).peekable();
    if required.peek().is_some()&&!required.any(|s|title.contains(s)) {return Some("奖品名称未命中仅参与关键词");}
    None
}
fn keyword_parts(value:&str)->impl Iterator<Item=&str> {
    value.split([',','，','\n','\r']).map(str::trim).filter(|s|!s.is_empty())
}
// 此处处理用户主动忽略的资格类型。通过过滤后仍要由免费策略核验费用和资格数据。
fn requirement_block(cfg:&Config,kind:&str,v:&Value)->Option<&'static str> {
    if kind=="anchor" {
        match num(&v["require_type"]) {
            1 if cfg.ignore_follow=>Some("已过滤需要关注的抽奖"),
            2 if cfg.ignore_medal=>Some("已过滤需要粉丝勋章的抽奖"),
            3 if cfg.ignore_guard=>Some("已过滤需要大航海的抽奖"),
            5 if cfg.ignore_level=>Some("已过滤需要主站等级的抽奖"),
            _=>None,
        }
    }else if cfg.ignore_fans_club&&num(&v["join_requirement"])==2 {Some("已过滤需要粉丝团的红包")}
    else if cfg.ignore_follow&&policy::red_free(v,v["_fans"]==true).is_ok_and(|follow|follow) {Some("已过滤需要关注的抽奖")}
    else {None}
}
// 未查过状态的来源只有配置号和代次可比。核实后，只要共享表已有身份，还要同时比对规范号和主播。
// 这里不核对直播状态，是否允许离线发现或手动参与由后续各自判断。
fn room_current(cfg:&RuntimeState,room:&Room)->bool {
    cfg.room_generations.get(&room.source)==Some(&room.generation)
        && (!room.checked || cfg.room_identities.get(&room.source).is_none_or(|identity|*identity==(room.id,room.anchor)))
}
// 离线探测关闭后，排队中的旧发现也不能触发新的自动参与。手动操作和结果核对独立处理。
fn discovery_current(cfg:&RuntimeState,room:&Room,kind:&str)->bool {
    room_current(cfg,room)&&cfg.live_allows(room.id,room.checked.then_some(room.live),kind=="red")
}
// 已返回的列表也可能携带参与或开奖证据；同一身份下，停播不能丢掉这类回执。
fn lottery_current(cfg:&RuntimeState,room:&Room,kind:&str,value:&Value)->bool {
    discovery_current(cfg,room,kind)||(room_current(cfg,room)
        &&(room.manual||server_joined(kind,value)||lottery_result::has_winners(kind,value)))
}
#[cfg(test)]
fn publish_room_identity(config:&RuntimeConfig,room:&mut Room,info:&RoomInfo)->bool {
    publish_room_identity_at(config,room,info,std::time::Instant::now())
}
// 已核实的身份变化与删除重加一样使旧请求失效，即使稍后又换回原主播也不能复用旧代次。
// 同一规范房间的其他别名失效后由调度器重新查证，避免旧别名继续向原主播发请求。
fn publish_room_identity_at(config:&RuntimeConfig,room:&mut Room,info:&RoomInfo,received:std::time::Instant)->bool {
    let mut state=config.lock().unwrap();
    if !room_current(&state,room)||state.room_live.get(&info.id).is_some_and(|s|s.received>received) {return false;}
    Arc::make_mut(&mut state.room_live).insert(info.id,ConfirmedLive{live:info.live,received});
    let identity=(info.id,info.anchor);
    if state.room_identities.get(&room.source)==Some(&identity) {return true;}
    let stale=state.room_identities.iter().filter_map(|(&source,&(id,anchor))|{
        (source==room.source || (id==info.id && anchor!=info.anchor)).then_some(source)
    }).collect::<Vec<_>>();
    for source in &stale {
        state.next_generation+=1;
        let generation=state.next_generation;
        Arc::make_mut(&mut state.room_generations).insert(*source,generation);
        Arc::make_mut(&mut state.room_identities).remove(source);
    }
    if !stale.is_empty() {
        state.revision+=1;
        state.wake.notify_one();
        room.generation=state.room_generations[&room.source];
    }
    Arc::make_mut(&mut state.room_identities).insert(room.source,identity);
    if !stale.is_empty() {state.prune_live();}
    true
}
fn red_scope_block(cfg:&RuntimeState,room:&Room)->Option<&'static str> {
    if room.manual {return None;}
    match cfg.red_scope.decide(room.source,room.id,room.anchor,cfg.red_uid,&cfg.red_wall,&cfg.red_groups,&cfg.room_identities,now()) {
        Decision::Allow=>None,
        Decision::Deny=>Some("不在红包自动参与范围内"),
        Decision::Unknown=>Some("红包自动参与范围未确认，请检查账号并刷新勋章墙"),
    }
}
/// 每次写入前按当前配置检查来源代次、时间、关键词和资格过滤。
/// 手动参与可绕过自动参与开关。涉及新增关注的请求还要核对自动关注开关。
fn write_guard(config:&RuntimeConfig,room:&Room,kind:&str,title:&str,end:u64,follow:bool,v:&Value)->Result<()> {
    let cfg=config.lock().unwrap();
    ensure!(cfg.safety.ready(),LocalCancellation("网络或调度中断，取消未发送请求"));
    ensure!(room_current(&cfg,room),LocalCancellation("房间已移除，取消未发送请求"));
    ensure!(room.manual||cfg.live_allows(room.id,room.checked.then_some(room.live),kind=="red"),
        LocalCancellation(if kind=="red" {"未开播红包检查已关闭，取消未发送请求"} else {"房间已下播，取消未发送请求"}));
    let block=if room.manual {filter_block(&cfg,title,end,now())}else{participation_block(&cfg,kind,title,end,now())};
    if let Some(reason)=block.or_else(||requirement_block(&cfg,kind,v)) {anyhow::bail!(LocalCancellation(reason));}
    if kind=="red" {if let Some(reason)=red_scope_block(&cfg,room) {anyhow::bail!(LocalCancellation(reason));}}
    ensure!(!follow||cfg.auto_follow,LocalCancellation("自动关注已关闭，取消未发送请求"));Ok(())
}
// 闭包固定本次复核得到的活动资料，配置则留到实际发送前再读。限速等待期间两者的生命周期不同。
fn guarded_api(api:&Api,config:&RuntimeConfig,room:&Room,kind:&str,title:&str,end:u64,follow:bool,v:&Value)->Api {
    let config=config.clone();let room=room.clone();let kind=kind.to_string();let title=title.to_string();let v=v.clone();
    api.with_write_guard(Arc::new(move||write_guard(&config,&room,&kind,&title,end,follow,&v)))
}
/// 参与回执明确成功记为 joined，业务拒绝记为 rejected。其余错误按发送边界处理，
/// 尚未尝试发送时记为 skipped，已尝试时保留 uncertain，避免下轮发现后重复提交。
fn finish_join(row:&mut Record,result:Result<Value>,write_started:bool)->LogEvent {
    match result {
        Ok(_)=>{row.status="joined".into();row.detail="接口已接受参与".into();LogEvent::Join},
        Err(e) if e.is::<crate::api::JoinRejected>()=>{row.status="rejected".into();row.detail=e.to_string();LogEvent::Always},
        Err(e)=>{
            row.detail=e.to_string();
            if write_started {row.status="uncertain".into();LogEvent::Always}
            else {row.status="skipped".into();skip_event(&e)}
        }
    }
}

// 已经取得业务回执或开奖证据后，本地保存仍可能失败。单独标记这类错误，避免误报为尚未提交。
#[derive(Debug)]
struct ReceiptSaveFailed(String);
impl std::fmt::Display for ReceiptSaveFailed {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        write!(f,"{}，本地账本保存失败，请核对平台记录",self.0)
    }
}
fn log_refresh_error(view:&Shared,manual:bool,key:ResultKey,error:anyhow::Error) {
    let ResultKey { room, id, .. } = key;
    let mode=if manual {"手动"} else {"定时"};
    if error.is::<ReceiptSaveFailed>() {log(view,format!("{mode}参与 {id} · {error:#}"));}
    else {room_log(view,LogEvent::Always,room,"",format_args!("{mode}参与 {id} 已取消，未提交参与请求 · {error:#}"));}
}
// 连接代次按每次建连分配。即便配置未改、房间代次未变，重连前的关闭事件也不能移除新连接。
fn socket_current<T>(active:&HashMap<u64,(u64,T)>,room:u64,generation:u64)->bool {
    active.get(&room).is_some_and(|(current,_)|*current==generation)
}
fn poll_interval(cfg:&Config,live:u64)->u64 {if live==1 {cfg.poll_seconds}else{cfg.offline_poll_seconds}}
// 三类工作的并发额度分别计算。它们的 HTTP 请求和参与、补查共用监控队列，勋章另行排队。
const ROOM_BATCH_SIZE:usize=50;
const ROOM_STATUS_WORKERS:usize=2;
const ROOM_POLL_WORKERS:usize=4;
const SOCKET_CONNECT_WORKERS:usize=4;
/// source 是配置中的房间号，id 在状态确认后是规范房间号。别名各查状态，共用规范房间的轮询和连接。
/// next、red_next、status_next 分别是天选、红包、房间状态的下次查询时间，单位为本机 Unix 秒。
/// 零表示立即到期，red_next 为最大值时暂停红包轮询。checked 为假时，live 的初始零值只作占位。
#[derive(Clone,Debug)]
struct Room {source:u64,generation:u64,id:u64,anchor:u64,name:String,title:String,live_time:Option<String>,live:u64,next:u64,red_next:u64,connected:bool,checked:bool,status_next:u64,anchor_hint:bool,red_hint:bool,manual:bool,idle:bool,last_red:u64,red_active:bool,
    anchor_poll:Option<PollCompletion>,red_poll:Option<PollCompletion>,status_retry:bool,needs_recheck:bool,
}
impl Room {
    fn new(source:u64)->Self {Self{source,generation:0,id:source,anchor:0,name:String::new(),title:String::new(),live_time:None,live:0,next:0,red_next:u64::MAX,connected:false,checked:false,status_next:0,anchor_hint:false,red_hint:false,manual:false,idle:false,last_red:0,red_active:false,
        anchor_poll:None,red_poll:None,status_retry:false,needs_recheck:false}}
    fn urgent(&self)->bool {self.anchor_hint||self.red_hint}
    fn retry_status(&mut self,time:u64) {
        self.status_retry=true;
        self.status_next=time.saturating_add(30);
    }
    // 到期时间归零负责唤醒，提示标志负责保留优先级，防止在途查询完成时把新提示推迟一个周期。
    fn hint(&mut self,red:bool,time:u64) {
        if red {self.red_hint=true;self.red_next=0;self.last_red=time;}
        else {self.anchor_hint=true;self.next=0;}
    }
    // 红包活跃只影响红包轮询和连接，不能代替真实的开播状态。
    fn red_interval(&self,cfg:&Config)->u64 {
        if self.live==1 {cfg.red_poll_seconds}
        else if self.red_active {cfg.red_poll_seconds.min(cfg.offline_poll_seconds)}
        else {cfg.offline_poll_seconds}
    }
    fn accepts_hint(&self,red:bool)->bool {self.checked&&(self.live==1||(red&&self.red_active))}
    fn wants_socket(&self)->bool {self.accepts_hint(true)&&!self.idle}
    fn due(&self)->u64 {if self.live==1 {self.next.min(self.red_next)}else{self.red_next}}
    fn key(&self)->(u64,u64) {(self.source,self.generation)}
}
fn sync_rooms(rooms:&mut Vec<Room>,cfg:&RuntimeState) {
    rooms.retain(|room|room_current(cfg,room));
    let present=rooms.iter().map(|room|room.source).collect::<HashSet<_>>();
    for source in &cfg.rooms {
        if !present.contains(source) {let mut room=Room::new(*source);room.generation=cfg.room_generations[source];rooms.push(room);}
    }
    rooms.sort_unstable_by_key(|room|room.source);
}
// 同一规范房间任一别名需要接收活动提示时保留共享连接。
fn prune_sockets(active:&mut HashMap<u64,(u64,tokio::task::AbortHandle)>,rooms:&mut [Room]) {
    let obsolete=active.keys().copied().filter(|id|!rooms.iter().any(|room|room.id==*id&&room.wants_socket())).collect::<Vec<_>>();
    for id in obsolete {if let Some((_,handle))=active.remove(&id){handle.abort();}for room in rooms.iter_mut().filter(|room|room.id==id){room.connected=false;}}
}
fn sync_room_config(rooms:&mut Vec<Room>,cfg:&RuntimeState,fallback:&mut HashSet<u64>,active:&mut HashMap<u64,(u64,tokio::task::AbortHandle)>) {
    // 删除后重加的房间及其单房间回退模式都属于新代次，必须先检查旧列表再替换。
    fallback.retain(|source|rooms.iter().any(|room|room.source==*source&&room_current(cfg,room)));
    sync_rooms(rooms,cfg);
    // 先移除过期连接，避免后续状态响应、排队事件或连接上限处理复用旧身份的连接。
    prune_sockets(active,rooms);
}
#[derive(Debug)]
struct RoomInfo {id:u64,anchor:u64,name:String,title:Option<String>,live_time:Option<String>,live:u64}
fn room_live_time(value:&Value)->Option<String> {
    room_live_time_in(value,&jiff::tz::TimeZone::try_system().ok()?)
}
fn room_live_time_in(value:&Value,zone:&jiff::tz::TimeZone)->Option<String> {
    // 批量接口的无偏移日期是中国标准时间；room_init 则返回 Unix 秒。
    // 不用本机发现时刻补齐缺失值，也不允许零日期和非日期文本流入快照。
    let stamp=if let Some(raw)=value.as_str() {
        let raw=raw.trim();
        if !raw.is_empty()&&raw.bytes().all(|byte|byte.is_ascii_digit()) {
            jiff::Timestamp::from_second(raw.parse::<i64>().ok()?).ok()?
        } else {
            if raw.len()!=19 {return None;}
            let date=jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M:%S",raw).ok()?;
            if date.year()<=0||date.strftime("%Y-%m-%d %H:%M:%S").to_string()!=raw {return None;}
            jiff::tz::TimeZone::fixed(jiff::tz::Offset::from_seconds(8*3600).ok()?).to_timestamp(date).ok()?
        }
    } else {jiff::Timestamp::from_second(value.as_i64()?).ok()?};
    if stamp.as_second()<=0 {return None;}
    let local=zone.to_datetime(stamp);
    if !(1..=9999).contains(&local.year()) {return None;}
    Some(local.strftime("%Y-%m-%d %H:%M:%S").to_string())
}
/// 规范房间号、主播身份和直播状态必须同时有效，不能把未知状态当作未开播。
fn room_info(value:&Value)->Result<RoomInfo> {
    let id=num(&value["room_id"]);let anchor=num(&value["uid"]);
    let live=value["live_status"].as_u64().or_else(||value["live_status"].as_str().and_then(|v|v.parse().ok()));
    ensure!(id>0&&anchor>0&&live.is_some_and(|v|v<=2),"房间身份或直播状态未知");
    Ok(RoomInfo{id,anchor,name:text(&value["uname"]).chars().take(200).collect(),title:value["title"].as_str().map(|title|title.chars().take(500).collect()),live_time:room_live_time(&value["live_time"]),live:live.unwrap()})
}
/// 兼容按短号或规范号索引的批量响应，取出条目后仍验证它确实属于请求房间。
fn batch_room_info(value:&Value,room:&Room)->Result<RoomInfo> {
    let rows=value["by_room_ids"].as_object().context("批量房间响应结构未知")?;
    // 旧规范号可能也是独立配置项。短号重新分配后，优先采信本批明确的映射。
    let direct=rows.get(&room.source.to_string());
    let row=direct.filter(|v|num(&v["room_id"])==room.source)
        .or_else(||rows.values().find(|v|num(&v["short_id"])==room.source))
        .or(direct).or_else(||rows.get(&room.id.to_string())).context("批量响应缺少房间")?;
    let info=room_info(row)?;
    ensure!(info.id==room.source||num(&row["short_id"])==room.source
        ||(info.id==room.id&&row["short_id"].is_null()),"批量响应房间不匹配");
    Ok(info)
}
// 开播通知要求同一房间、同一主播从非直播转为直播。首次查询已在直播时不补发通知。
fn went_live(room:&Room,info:&RoomInfo)->bool {
    room.checked&&room.id==info.id&&room.anchor==info.anchor&&room.live!=1&&info.live==1
}
fn fill_saved_host(info:&mut RoomInfo,saved:Option<(u64,String)>) {
    if let Some((id,name))=saved {
        if info.id==id && info.name.trim().is_empty() {info.name=name;}
    }
}
fn apply_room_info(room:&mut Room,info:RoomInfo,cfg:&Config,time:u64) {
    // 首次确认、身份变化或直播状态切换时重新调度活动。普通状态刷新不会推迟已有的抽奖查询。
    if !room.checked||room.id!=info.id||room.live!=info.live||room.anchor!=info.anchor {
        room.anchor_hint=false;room.red_hint=false;
        // 同一房间下播时保留已确认有红包的连接，立即复查。换房或换主播时不能继承。
        if !room.checked||room.id!=info.id||room.anchor!=info.anchor||!cfg.offline_red {room.red_active=false;}
        room.idle=false;room.last_red=time;
        room.anchor_poll=None;room.red_poll=None;
        room.next=0;
        room.red_next=if info.live==1||cfg.offline_red {0}else{u64::MAX};
    }
    let identity_changed=room.id!=info.id || room.anchor!=info.anchor;
    if identity_changed || info.live!=1 || room.live!=1 {room.live_time=None;}
    if info.live==1 {
        if let Some(live_time)=info.live_time {room.live_time=Some(live_time);}
    }
    if identity_changed {room.name.clear();room.title.clear();}
    room.id=info.id;room.anchor=info.anchor;room.live=info.live;room.checked=true;
    if !info.name.trim().is_empty(){room.name=info.name;}
    // 回退接口可能省略标题，此时沿用同一身份的旧标题。明确返回空字符串则清空。
    if let Some(title)=info.title {room.title=title;}
    room.status_retry=false;
    room.needs_recheck=false;
    room.status_next=time.saturating_add(if room.idle {cfg.idle_poll_seconds}else{poll_interval(cfg,room.live)});
}
// 先排除正在轮询的规范房间，再在已到期项中优先处理弹幕提示。非直播房间只看红包时间。
fn next_poll(rooms:&[Room],busy:&HashSet<u64>,time:u64,cfg:&RuntimeState)->Option<usize> {
    // 另一别名或参与复核可先确认下播。跳过暂不可查的到期项，避免反复派发空任务。
    rooms.iter().enumerate().filter(|(_,r)|r.checked&&!r.needs_recheck&&r.due()<=time&&!busy.contains(&r.id)
        &&(cfg.live_allows(r.id,Some(r.live),false)||(cfg.offline_red&&r.red_next<=time)))
        .min_by_key(|(_,r)|(!r.urgent(),r.due(),r.live!=1,r.source)).map(|(i,_)|i)
}
fn poll_started(rooms:&mut [Room],id:u64) {
    // 一次弹幕提示属于规范房间，同时消费所有短号别名的提示，避免重复轮询。
    for room in rooms.iter_mut().filter(|r|r.id==id) {room.anchor_hint=false;room.red_hint=false;}
}
fn next_status(rooms:&[Room],busy:&HashSet<u64>,fallback:&HashSet<u64>,time:u64)->Option<(Vec<u64>,bool)> {
    let mut due:Vec<_>=rooms.iter().filter(|r|r.status_next<=time&&!busy.contains(&r.source)).collect();
    due.sort_unstable_by_key(|r|(r.status_next,r.source));
    let first=*due.first()?;
    // 最早到期的房间决定本轮路径，避免单房间回退任务长期被批量任务挤占。
    if fallback.contains(&first.source) {return Some((vec![first.source],false));}
    Some((due.into_iter().filter(|r|!fallback.contains(&r.source)).take(ROOM_BATCH_SIZE).map(|r|r.source).collect(),true))
}
/// 用同一接收时刻换算本机开奖时间和发布时刻，分别用于截止检查和参与等待窗口。
/// 移除相对时间和服务端时钟字段，避免出队时再次换算而延长活动有效期。
fn freeze_lottery_time(value:&mut Value,time:u64) {
    let end=policy::end_at_at(value,time);
    let published=timing::published_at(value,time);
    let start=crate::lottery_info::api_start_time(value);
    if let Some(object)=value.as_object_mut() {
        for key in ["current_time","current_timestamp","currentTime","time","start_time","last_time","startTime","lastTime","endTime"] {object.remove(key);}
        if let Some(start)=start {object.insert("_start_at".into(),json!(start));}
        object.insert("end_time".into(),json!(end));
        object.insert("_published".into(),json!(published));
    }
}
/// Lottery 携带接口发现的活动，Hint 只登记弹幕线索，两者都须核对来源代次。
/// Result 按已有账本身份处理，移除监控房间后仍可核对原有记录。
enum Work {Lottery{room:Room,kind:&'static str,value:Value},Hint{room:Room,kind:&'static str,value:Value},Result{room:u64,kind:String,value:Value}}
// 获取队列容量时保留同一个等待对象，每隔 50 毫秒检查停止信号，避免反复回到队尾。
// 返回 false 表示因停止而放弃入队，接收方意外关闭则报错。已入队结果另有收尾时间预算。
async fn send_result(results:&mpsc::Sender<Work>,event:Work,stop:&AtomicBool)->Result<bool> {
    let reserve=results.reserve();
    tokio::pin!(reserve);
    loop {
        if stop.load(Ordering::Relaxed) {return Ok(false);}
        tokio::select! {
            permit=&mut reserve=>match permit {
                Ok(permit)=>{permit.send(event);return Ok(true);},
                Err(_) if stop.load(Ordering::Relaxed)=>return Ok(false),
                Err(_)=>anyhow::bail!("开奖结果处理队列已关闭"),
            },
            _=tokio::time::sleep(Duration::from_millis(50))=>{},
        }
    }
}
// 只发布界面关心的字段，未确认的直播状态用 None 表示。仅轮询时间改变时不更新视图版本，
// 从而避免重复刷新界面或写入相同的房间资料。
fn refresh_rooms(view:&Shared,rooms:&[Room]) {
    let mut v=view.lock().unwrap();
    let unchanged=v.rooms.len()==rooms.len()&&v.rooms.iter().zip(rooms).all(|(old,room)|
        old.source==room.source&&old.id==room.id&&old.anchor==room.anchor&&old.name==room.name&&old.title==room.title&&old.live_time==room.live_time&&old.live==room.checked.then_some(room.live)&&old.connected==room.connected);
    if unchanged {return;}
    v.rooms.resize_with(rooms.len(),RoomSnapshot::default);
    for (snapshot,room) in v.rooms.iter_mut().zip(rooms) {
        snapshot.source=room.source;
        snapshot.id=room.id;
        snapshot.anchor=room.anchor;
        if snapshot.name!=room.name {snapshot.name.clone_from(&room.name);}
        if snapshot.title!=room.title {snapshot.title.clone_from(&room.title);}
        if snapshot.live_time!=room.live_time {snapshot.live_time.clone_from(&room.live_time);}
        snapshot.live=room.checked.then_some(room.live);
        snapshot.connected=room.connected;
    }
    v.rooms_revision+=1;
    v.revision+=1;
}
// 视图还会因开关播、断线和重连而刷新。持久化只比较已核实来源的规范号、名称和标题。
fn changed_rooms(rooms:&[RoomSnapshot],saved:&HashMap<u64,RoomSnapshot>)->Vec<RoomSnapshot> {
    rooms.iter().filter(|r|r.live.is_some() && saved.get(&r.source).is_none_or(|old|
        old.id!=r.id || old.name!=r.name || old.title!=r.title)).cloned().collect()
}
async fn run(config:RuntimeConfig,api:Api,mut ledger:Ledger,stop:Arc<AtomicBool>,view:Shared,manual:mpsc::Receiver<ManualJoin>)->Result<()> {
    let nav=api.nav().await?;let uid=num(&nav["mid"]);
    ensure!(uid>0&&nav["isLogin"]==true,"登录失效，请保存有效Cookie");
    api.check_uid(uid)?;
    config.lock().unwrap().red_uid=uid;
    {let mut v=view.lock().unwrap();v.account=text(&nav["uname"]).to_owned();v.running=true;v.revision+=1;}
    event_log(&view,LogEvent::Monitor,"账号已确认，启动房间监控");
    for target in ledger.follow_reviews(uid)? {
        log(&view,format!("上次关注 UID {target} 时未收到可靠回执，请手动核对。不会自动重发或取关"));
    }
    // 结果和发现分开限容。发现积压时，开奖证据仍有自己的入队空间。
    let (work_tx,work_rx)=mpsc::channel(64);
    let (result_tx,result_rx)=mpsc::channel(64);
    let worker_done=Arc::new(AtomicBool::new(false));
    let monitor = {
        let (cfg, client, flag, state) = (config.clone(), api.clone(), stop.clone(), view.clone());
        async move { monitor_rooms(&cfg, &client, uid, &flag, &state, work_tx, result_tx).await }
    };
    let worker=process_work(&config,&api,uid,&mut ledger,&stop,&worker_done,&view,work_rx,result_rx,manual);
    let result=supervise_monitor(monitor, worker, &worker_done).await;
    // 等监控和消费都已退出再收尾，避免最后一次状态转换落在工作线程退出之后。
    let saved=api.flush_stream_events(|events|ledger.save_stream_events(events)).context("停止前保存开关播观测失败");
    finish_monitor(result,saved)
}

// 账本由 block_on 调用线程独占。只读调度交给运行时线程，避免同步写库阻塞房间轮询。
async fn supervise_monitor(
    monitor: impl std::future::Future<Output = Result<()>> + Send + 'static,
    worker: impl std::future::Future<Output = Result<()>>,
    worker_done: &AtomicBool,
) -> Result<()> {
    let mut task = tokio::spawn(monitor);
    tokio::pin!(worker);
    let (joined, saved) = tokio::select! {
        result = &mut task => {
            // 即使监控异常退出，已发出的提交也要等回执和账本写入完成。
            worker_done.store(true, Ordering::Relaxed);
            (result, worker.await)
        }
        result = &mut worker => {
            if result.is_err() { task.abort(); }
            (task.await, result)
        }
    };
    let monitored = match joined {
        Ok(result) => result,
        // 消费端失败时上面会主动中止监控，不再把由此产生的取消包装成第二个故障。
        Err(error) if error.is_cancelled() && saved.is_err() => Ok(()),
        Err(error) => Err(error).context("房间监控任务异常退出"),
    };
    finish_monitor(monitored, saved)
}
fn finish_monitor(monitor:Result<()>,worker:Result<()>)->Result<()> {
    match (monitor,worker) {
        (Err(reason),Err(save))=>Err(save.context(format!("监控失败：{reason:#}；参与处理或收尾也失败"))),
        (result,Ok(()))|(Ok(()),result)=>result,
    }
}
/// 一个消费者串行处理账本读写和参与。多个分支同时就绪时，依次优先处理结果、定时工作、
/// 手动请求和普通发现。选中的分支执行完再接收下一项，结果不会打断正在进行的提交。
async fn process_work(config:&RuntimeConfig,api:&Api,uid:u64,ledger:&mut Ledger,stop:&Arc<AtomicBool>,done:&Arc<AtomicBool>,view:&Shared,mut work:mpsc::Receiver<Work>,mut results:mpsc::Receiver<Work>,mut manual:mpsc::Receiver<ManualJoin>)->Result<()> {
    let mut last_expiry_scan=None;
    let mut maintenance=now()+3600;
    let mut rooms_due=0;
    let mut stream_retry=0;
    let mut unfollow_due=0;
    let mut saved_revision=None;
    let mut saved_rooms=HashMap::<u64,RoomSnapshot>::new();
    let mut waiting=timing::Waiting::default();
    let mut next_tick=tokio::time::Instant::now();
    while !stop.load(Ordering::Relaxed)&&!done.load(Ordering::Relaxed) {
        if work.is_closed()&&results.is_closed()&&work.is_empty()&&results.is_empty(){break;}
        tokio::select! {
            biased;
            Some(event)=results.recv()=>if let Work::Result{room,kind,value}=event {apply_result(ledger,uid,room,&kind,&value,view,config)?;},
            _=tokio::time::sleep_until(next_tick)=>{
                next_tick=tokio::time::Instant::now()+Duration::from_secs(1);
                let safety=config.lock().unwrap().safety;
                if !safety.ready() {continue;}
                let time=now();if last_expiry_scan!=Some(time) {ledger.expire_results(time)?;last_expiry_scan=Some(time);}
                if time>=stream_retry {
                    if let Err(error)=api.flush_stream_events(|events|ledger.save_stream_events(events)) {
                        log(view,format!("保存开关播观测失败，稍后重试：{error:#}"));
                        stream_retry=time.saturating_add(30);
                    }
                }
                if time>=maintenance {
                    let current=config.lock().unwrap().config.clone();
                    ledger.maintain(current.history_retention_days,current.db_log_retention_days)?;
                    maintenance=time+3600;
                }
                // 只在持有视图锁时复制变动的快照。保存失败不推进已保存版本，留待下一次检查。
                if time>=rooms_due {
                    rooms_due=time+30;
                    let snapshot={
                        let state=view.lock().unwrap();
                        (saved_revision!=Some(state.rooms_revision)).then(|| {
                            if saved_rooms.len()>state.rooms.len().saturating_mul(2) {
                                let sources=state.rooms.iter().map(|r|r.source).collect::<HashSet<_>>();
                                saved_rooms.retain(|source,_|sources.contains(source));
                            }
                            let changed=changed_rooms(&state.rooms,&saved_rooms);
                            (state.rooms_revision,changed)
                        })
                    };
                    if let Some((revision,rooms))=snapshot {
                        match if rooms.is_empty() {Ok(())} else {ledger.save_rooms(&rooms)} {
                            Ok(())=>{
                                saved_revision=Some(revision);
                                for room in rooms {saved_rooms.insert(room.source,room);}
                            },
                            Err(e)=>log(view,format!("保存房间资料失败：{e:#}")),
                        }
                    }
                }
                // 每轮最多重查一个到期计划。还有计划时缩短唤醒间隔，业务截止时间仍按 Unix 秒判断。
                // 没有到期计划、没有待处理的发现和手动请求且未冷却时，才尝试处理一条自动取关。
                let due=waiting.pop(&config.lock().unwrap(),time);
                if !waiting.is_empty() {next_tick=tokio::time::Instant::now()+Duration::from_millis(200);}
                if let Some(request)=due {
                    let key=request.key;
                    if let Err(e)=refresh_join(request,false,api,config,uid,ledger,view,stop).await {log_refresh_error(view,false,key,e);}
                } else if time>=unfollow_due && api.cooldown_seconds()==0 && work.is_empty() && manual.is_empty() && config.lock().unwrap().auto_unfollow {
                    unfollow_due=time+5;
                    let shared=config.clone();
                    let guarded=api.with_additional_write_guard(Arc::new(move||{
                        let current=shared.lock().unwrap().safety;
                        ensure!(current.epoch==safety.epoch&&current.ready(),LocalCancellation("网络或调度中断，取消未发送的取关"));
                        Ok(())
                    }));
                    auto_unfollow::process_one(&guarded,config,uid,ledger,view,time).await?;
                }
            },
            Some(request)=manual.recv()=>{
                // 同一场次的手动请求取代内存中的等待计划，随后仍须检查账本防重状态。
                let key=request.key;
                waiting.cancel(key);
                if let Err(e)=refresh_join(request,true,api,config,uid,ledger,view,stop).await {log_refresh_error(view,true,key,e);}
            },
            Some(event)=work.recv()=>match event {
                Work::Lottery{room,kind,value}=>{
                    if !lottery_current(&config.lock().unwrap(),&room,kind,&value) {continue;}
                    let id=match result_identity(kind,room.id,&value) {
                        Ok(Some(id))=>id,Ok(None)=>continue,
                        Err(e)=>{room_log(view,LogEvent::Always,room.id,&room.name,format_args!("抽奖处理：{e:#}"));continue;}
                    };
                    // 单一消费者持有同键条目，等待计划、初次处理和首次落盘共用一次完整查账。
                    let mut entry=ledger.entry(uid,room.id,kind,id)?;
                    if waiting.defer(config,uid,&room,kind,id,&value,&mut entry,view)? {
                        next_tick=next_tick.min(tokio::time::Instant::now()+Duration::from_millis(200));
                        continue;
                    }
                    if let Err(e)=handle_entry(api,config,uid,&room,kind,id,value,&mut entry,view,stop).await {room_log(view,LogEvent::Always,room.id,&room.name,format_args!("抽奖处理：{e:#}"));}
                },
                // 只为首次出现的活动保存待核实记录。弹幕提示不覆盖已有状态，也不直接发起参与。
                Work::Hint{room,kind,value}=>if discovery_current(&config.lock().unwrap(),&room,kind) {
                    if let Ok(Some(id))=result_identity(kind,room.id,&value) {
                        let mut entry=ledger.entry(uid,room.id,kind,id)?;
                        if entry.previous().is_none() {
                            let title=if kind=="anchor"{text(&value["award_name"])}else{"人气红包"};
                            let row=Record{uid,room:room.id,kind:kind.into(),id,title:title.chars().take(300).collect(),status:"found".into(),detail:"弹幕发现，等待接口核实".into(),end:policy::end_at(&value),updated:now(),info:crate::lottery_info::LotteryInfo::capture(kind,&room.name,&value)};
                            entry.put(row.clone())?;notify_discovery(&row,config,view);
                        }
                    }
                },
                Work::Result{..}=>unreachable!(),
            },
        }
    }
    // 正常退出循环后只处理已入队的结果。每取一条前检查两秒预算，不中断正在保存的那一条，
    // 因此可能留有待补查结果，也无法用这个预算限制整个线程的退出耗时。
    results.close();
    let started=std::time::Instant::now();
    let mut drained=0;
    while started.elapsed()<Duration::from_secs(2) {
        let Ok(Work::Result{room,kind,value})=results.try_recv() else {break;};
        apply_result(ledger,uid,room,&kind,&value,view,config)
            .with_context(||format!("收尾处理失败，待补查 {} 条开奖结果",results.len()+1))?;
        drained+=1;
    }
    if drained>0||!results.is_empty() {
        log(view,format!("停止前处理 {drained} 条开奖结果，剩余 {} 条待补查",results.len()));
    }
    Ok(())
}
async fn monitor_rooms(config:&RuntimeConfig,api:&Api,uid:u64,stop:&Arc<AtomicBool>,view:&Shared,work:mpsc::Sender<Work>,results:mpsc::Sender<Work>)->Result<()> {
    // 此调度器仅做读取和事件转发；所有参与写入及账本提交由 process_work 负责。
    let mut last_cooldown=false;
    let mut watch=connectivity::Watch::default();
    let (tx,mut rx)=mpsc::channel::<(u64,u64,SocketEvent)>(64);
    let mut retries=HashMap::<u64,SocketRetry>::new();
    let mut busy_warned=HashMap::<u64,u64>::new();
    let mut recent_hints=RecentHints::default();
    let initial=config.lock().unwrap().clone();
    let mut sockets=JoinSet::new();
    let mut active=HashMap::<u64,(u64,tokio::task::AbortHandle)>::new();let mut generation=0u64;
    let mut rooms=Vec::new();sync_rooms(&mut rooms,&initial);
    // 缓存只用于显示，不作为状态查询、抽奖或连接的房间身份。
    let mut saved_hosts=view.lock().unwrap().rooms.iter().filter(|r|!r.name.trim().is_empty())
        .map(|r|(r.source,(r.id,r.name.clone()))).collect::<HashMap<_,_>>();
    for room in &mut rooms {
        if let Some((_,name))=saved_hosts.get(&room.source) {room.name.clone_from(name);}
    }
    let mut rooms_revision=initial.revision;
    // 任务编号用于回收一次派发，来源代次用于判断返回值还属于哪些房间。批量任务可只剩部分来源有效。
    // 任务集合接收完成结果，另存取消句柄，便于配置变化时按来源撤销仍在等待的读取。
    let mut statuses=JoinSet::<(u64,Vec<(u64,u64)>,bool,std::time::Instant,Result<Value>)>::new();let mut fallback=HashSet::new();
    let mut status_tasks=HashMap::<u64,(Vec<(u64,u64)>,tokio::task::AbortHandle)>::new();
    let mut polls=JoinSet::<(u64,Room,PollOutcome)>::new();
    let mut idle_scan=None;
    let mut running=timing::RunningRooms::default();
    let mut poll_tasks=HashMap::<u64,(Room,tokio::task::AbortHandle)>::new();let mut result_jobs=JoinSet::<(Record,Option<u64>,Result<Value>)>::new();let mut task_generation=0u64;
    let mut previous_config=initial.config.clone();
    let mut result_schedule=ResultSchedule::default();let mut last_result_scan=None;
    let mut history=JoinSet::<(Option<u64>,Result<()>)>::new();let mut next_history=0;
    // 每秒扫描到期任务，错过的节拍不逐一补跑。网络完成、弹幕和配置通知也可以提前唤醒循环。
    // 每轮先核对配置并回收已完成任务，再按空出的额度派发新工作。
    let mut tick=tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    refresh_rooms(view,&rooms);
    while !stop.load(Ordering::Relaxed){
        let (mut status,mut poll,mut result_job,mut socket,mut event,mut history_job)=(None,None,None,None,None,None);
        tokio::select! {
            _=tick.tick()=>{},
            _=initial.wake.notified()=>{},
            item=rx.recv()=>event=item,
            item=statuses.join_next(),if !statuses.is_empty()=>status=item,
            item=polls.join_next(),if !polls.is_empty()=>poll=item,
            item=result_jobs.join_next(),if !result_jobs.is_empty()=>result_job=item,
            item=sockets.join_next(),if !sockets.is_empty()=>socket=item,
            item=history.join_next(),if !history.is_empty()=>history_job=item,
        }
        if stop.load(Ordering::Relaxed)||api.expired() {break;}
        let cfg=watch.tick(config,&mut rooms,view)?;
        if rooms_revision!=cfg.revision {
            sync_room_config(&mut rooms,&cfg,&mut fallback,&mut active);rooms_revision=cfg.revision;
            // 将旧配置一并交给调度函数，调整间隔时计入已经等待的时间，保留已到期的紧急查询。
            let time=now();
            for room in &mut rooms {timing::reschedule(room,&previous_config,&cfg,time);}
            previous_config=cfg.config.clone();idle_scan=None;
            if !cfg.idle_enabled {running=timing::RunningRooms::default();}
        }
        // 批量状态任务只要还有一个有效来源就继续，返回后再逐项检查代次。
        // 单房间轮询还要匹配原规范房间号。参与写入在独立的消费循环中完成，不在这里取消。
        status_tasks.retain(|_,(keys,handle)|{let keep=keys.iter().any(|(source,generation)|cfg.room_generations.get(source)==Some(generation));if !keep{handle.abort();}keep});
        poll_tasks.retain(|_,(old,handle)|{let keep=rooms.iter().any(|room|room.key()==old.key()&&room.id==old.id);if !keep{handle.abort();}keep});
        result_schedule.update(&cfg);
        while let Some(done)=status.take().or_else(||statuses.try_join_next()) {
            match done {
                Ok((token,keys,batch,received,response))=>{
                    if status_tasks.remove(&token).is_none(){continue;}
                    // 在排队时进入冷却的任务没有发出请求，保留原到期时间。
                    if response.as_ref().is_err_and(|e|e.is::<CooldownActive>()){continue;}
                    // 整批请求出错时合并报告，并把仍有效的房间推迟 30 秒再查。
                    // 仅当批量响应本身成功而具体条目不可用时，才将该房间切到单房间查询。
                    if batch&&response.is_err() {
                        let mut current=Vec::new();
                        for room in rooms.iter_mut().filter(|room|keys.contains(&room.key())) {
                            if room_current(&config.lock().unwrap(),room) {room.retry_status(now());current.push(room);}
                        }
                        if !current.is_empty() {
                            let detail=format!("批量房间状态查询失败，{}后重试：{:#}",crate::duration_format::format_seconds(30),response.unwrap_err());
                            if let [room]=current.as_slice() {
                                room_log(view,LogEvent::Always,room.id,&room.name,detail);
                            } else {
                                let names=current.iter().map(|r|r.name.trim()).filter(|n|!n.is_empty()).take(3).collect::<Vec<_>>();
                                let prefix=if names.is_empty() {String::new()} else {format!("{} · ",names.join("、"))};
                                log(view,format!("{prefix}共 {} 个直播间 · {detail}",current.len()));
                            }
                        }
                        continue;
                    }
                    for (source,generation) in keys {
                        // sync_rooms 始终按配置号排序，批量返回无需逐条线性扫描全部房间。
                        let Ok(index)=rooms.binary_search_by_key(&source,|r|r.source) else {continue;};
                        let room=&mut rooms[index];
                        if room.generation!=generation {continue;}
                        if !room_current(&config.lock().unwrap(),room){continue;}
                        let info=match &response {Ok(v)=>if batch {batch_room_info(v,room)}else{room_info(v)},Err(e)=>Err(anyhow::anyhow!("{e:#}"))};
                        match info {
                            Ok(mut info)=>{
                                // 先通过配置代次、短号和响应校验，再把本次实查结果交给勋章墙。
                                if !publish_room_identity_at(config,room,&info,received) {continue;}
                                api.record_room(info.id,info.anchor,info.live,received);
                                fill_saved_host(&mut info,saved_hosts.remove(&source));
                                let changed=!room.checked||room.live!=info.live||room.id!=info.id;
                                let went_live=went_live(room,&info);
                                apply_room_info(room,info,&cfg,now());fallback.remove(&source);
                                if went_live&&cfg.live_notice_rooms.contains(&source) {
                                    crate::notification::enqueue_live(&mut view.lock().unwrap(), &cfg, source, room.id, room.anchor, &room.name, &room.title);
                                }
                                if changed {
                                    let status=match room.live {1=>"直播中",2=>"轮播中",_=>"未开播"};
                                    room_log(view,LogEvent::RoomStatus,room.id,&room.name,status);
                                }
                            },
                            Err(e) if batch=>{fallback.insert(source);room.status_next=0;room_log(view,LogEvent::Always,source,&room.name,format_args!("批量状态查询失败，改用单房间查询：{e}"));},
                            Err(e)=>{room.retry_status(now());room_log(view,LogEvent::Always,source,&room.name,format_args!("状态查询：{e}"));},
                        }
                    }
                },
                Err(e) if e.is_cancelled()=>{},
                Err(e)=>return Err(e).context("房间状态任务异常"),
            }
        }
        while let Some(done)=poll.take().or_else(||polls.try_join_next()) {
            match done {
                Ok((token,old,result))=>{
                    if poll_tasks.remove(&token).is_none()||!room_current(&config.lock().unwrap(),&old)||!rooms.iter().any(|room|room.key()==old.key()&&room.id==old.id){continue;}
                    let id=old.id;
                    let time=now();
                    // 同一房间的别名共享一次轮询的调度结果，但不能把旧直播状态或旧主播的周期带给新场次。
                    for room in rooms.iter_mut().filter(|r|r.id==id&&r.live==old.live&&r.anchor==old.anchor) {
                        result.schedule(room,&cfg,time);
                    }
                    if !stop.load(Ordering::Relaxed) {
                        for (name,outcome) in [("天选",result.anchor),("红包",result.red)] {
                            if let Some(Err(e))=outcome {room_log(view,LogEvent::Always,id,&old.name,format_args!("{name}查询：{e:#}"));}
                        }
                    }
                },
                Err(e) if e.is_cancelled()=>{},
                Err(e)=>return Err(e).context("房间轮询任务异常"),
            }
        }
        // 天选按房间查询，确认换场后停止对旧场次的逐条补查。中奖历史和推送仍可修正旧记录。
        // 红包按活动编号查询，响应省略编号时可以由原请求补齐，冲突或非法编号则丢弃。
        while let Some(done)=result_job.take().or_else(||result_jobs.try_join_next()) {
            let (row,sent_at,response)=done.context("开奖查询任务异常")?;
            if let Some(sent_at)=sent_at {result_schedule.started(&row,sent_at,cfg.result_check_seconds);}
            match response {
                // 天选名单可能延迟返回。空值不能证明换场或未中奖，保留上面登记的补查计划。
                Ok(Value::Null) if row.kind=="anchor"=>continue,
                Ok(mut value)=>{
                    if row.kind=="anchor"&&matches!(result_identity("anchor",row.room,&value),Ok(Some(id)) if id!=row.id) {
                        result_schedule.replaced.insert(result_key(&row));
                        room_log(view,LogEvent::Ended,row.room,&row.info.host,format_args!("天选 {} 已换场，等待中奖历史或推送核对",row.id));continue;
                    }
                    if let Err(e)=bind_result(&row,&mut value) {room_log(view,LogEvent::Always,row.room,&row.info.host,format_args!("开奖查询 {}：{e}，已忽略",row.id));continue;}
                    if !send_result(&results,Work::Result{room:row.room,kind:row.kind,value},stop).await? {
                        log(view,"监控已停止，1 条未入队开奖结果待补查");return Ok(());
                    }
                },
                Err(e)=>if !stop.load(Ordering::Relaxed)&&!e.is::<LocalCancellation>() {room_log(view,LogEvent::Always,row.room,&row.info.host,format_args!("开奖查询 {}：{e}",row.id));},
            }
        }
        // 调低上限时按规范房间号排序，优先保留编号较小的现有连接，避免依赖哈希表遍历顺序。
        if active.len()>cfg.websocket_limit {
            let mut ids=active.keys().copied().collect::<Vec<_>>();ids.sort_unstable();
            for id in ids.into_iter().skip(cfg.websocket_limit) {
                if let Some((_,handle))=active.remove(&id) {handle.abort();}
                for r in rooms.iter_mut().filter(|r|r.id==id) {r.connected=false;}
            }
        }
        // 正常结束与错误都排在该连接的最后一条业务消息之后，不能因任务先结束就丢弃队列尾部。
        while let Some((room,token,event))=event.take().or_else(||rx.try_recv().ok()){
            if !socket_current(&active,room,token)||!rooms.iter().any(|r|r.id==room&&room_current(&config.lock().unwrap(),r)) {continue;}
            let mut msg=match event {
                SocketEvent::Open=>{
                    watch.open(room);
                    for r in rooms.iter_mut().filter(|r|r.id==room) {r.connected=true;}
                    room_log(view,LogEvent::Room,room,"","连接已建立");
                    continue;
                }
                SocketEvent::Closed(retry,reason)=>{
                    watch.close(room);
                    active.remove(&room);
                    for r in rooms.iter_mut().filter(|r|r.id==room) {r.connected=false;}
                    if !stop.load(Ordering::Relaxed)&&rooms.iter().any(|r|r.id==room&&r.wants_socket()) {
                        retry.report(view,room,reason);
                        retries.insert(room,retry);
                    }
                    continue;
                }
                SocketEvent::Lottery(msg)=>msg,
            };
            let cmd=text(&msg["cmd"]);
            if cmd=="ANCHOR_LOT_AWARD"||cmd.ends_with("WINNER_LIST") {
                let kind=if cmd.starts_with("ANCHOR"){"anchor"}else{"red"};
                let Some(value)=msg.get_mut("data").map(Value::take) else {continue;};
                if !send_result(&results,Work::Result{room,kind:kind.into(),value},stop).await? {
                    log(view,"监控已停止，1 条未入队弹幕结果待补查");return Ok(());
                }
            }
            else if cmd.contains("ANCHOR_LOT")||cmd.contains("RED_POCKET") {
                // 发现提示允许在队列忙时放弃。即使消息不足以建档，也会唤醒同一房间对应类别的轮询。
                // 为等待容量的轮询条目保留约四分之一空间；开奖结果走独立队列。
                let red=cmd.contains("RED_POCKET");
                if let Some(r)=rooms.iter().find(|r|r.id==room&&r.accepts_hint(red)) {
                    if let Some(hint)=socket_hint(r,cmd,&msg["data"]) {
                        if !recent_hints.enqueue(&work,hint,now()) {
                            if busy_warning_due(&mut busy_warned,room,now()) {
                                room_log(view,LogEvent::Always,room,&r.name,"发现队列繁忙，活动发现改由轮询核实");
                            }
                        }
                    }
                }
                let time=now();
                for r in rooms.iter_mut().filter(|r|r.id==room&&r.accepts_hint(red)){r.hint(red,time);}
            }
        }
        while let Some(result)=socket.take().or_else(||sockets.try_join_next()){
            // 主动取消时调度器已回收连接。其余异常退出可能没有关闭事件，按任务编号找回原连接，
            // 避免误关同一房间的替代连接。正常完成则由队列中的 Closed 事件处理。
            if let Err(e)=result {
                if e.is_cancelled(){continue;}
                if let Some(id)=active.iter().find_map(|(&id,(_,h))|(h.id()==e.id()).then_some(id)) {
                    watch.close(id);
                    active.remove(&id);
                    for r in rooms.iter_mut().filter(|r|r.id==id) {r.connected=false;}
                    retries.insert(id,SocketRetry::default());
                    room_log(view,LogEvent::Always,id,"",format_args!("连接任务异常，{}后重试：{e}",crate::duration_format::format_seconds(30)));
                }
            }
        }
        let time=now();
        // 按账号和账本版本缓存各房间的最晚活动结束时间。跨秒时只需重新判断是否仍有进行中的活动。
        if cfg.idle_enabled&&idle_scan!=Some(time) {
            idle_scan=Some(time);
            {
                let state=view.lock().unwrap();
                running.update(&state.records,uid,state.records_revision);
            }
            for room in &mut rooms {
                if !room.needs_recheck&&timing::update_idle(room,&cfg,time,running.active(room.id,time)) {
                    let label=if room.idle {"已闲置降频"}else{"已恢复正常检查"};
                    room_log(view,LogEvent::RoomStatus,room.id,&room.name,label);
                }
            }
        }
        prune_sockets(&mut active,&mut rooms);
        retries.retain(|id,_|rooms.iter().any(|r|r.wants_socket()&&r.id==*id));
        busy_warned.retain(|id,_|rooms.iter().any(|r|r.id==*id));
        if stop.load(Ordering::Relaxed)||api.expired() {break;}
        let cooling_down=api.cooldown_seconds()>0;
        let allowed=watch.checking(view,cooling_down,api.login_unverified())&&cfg.safety.ready();
        for id in watch.stale(&active,allowed) {
            if let Some((_,handle))=active.remove(&id) {handle.abort();}
            watch.close(id);
            let retry=SocketRetry::default();
            retry.report(view,id,Some("恢复后未收到心跳回复".into()));
            retries.insert(id,retry);
        }
        // 连接认证后才解析出的别名也要显示已连接。仅在准备中的连接虽占额度，还不能显示就绪。
        let connected=rooms.iter().filter(|room|room.connected&&active.contains_key(&room.id)).map(|room|room.id).collect::<HashSet<_>>();
        for room in &mut rooms {room.connected=connected.contains(&room.id);}
        // 只在进入和退出冷却时记录一次状态。冷却期间暂停新查询和新连接，已有连接仍可推送结果。
        if cooling_down!=last_cooldown {
            event_log(view,LogEvent::Monitor,if cooling_down {
                "冷却中，暂停房间状态、天选、红包轮询和新连接，结束后自动恢复"
            } else {
                "冷却结束，恢复正常监控"
            });
            last_cooldown=cooling_down;
        }
        // active 包括认证前的连接，按规范房间去重。准备中的连接同时占用总额度和并发准备额度。
        let mut connecting=active.len()-connected.len();
        for room in &rooms {
            if !allowed||active.len()>=cfg.websocket_limit||connecting>=SOCKET_CONNECT_WORKERS||!watch.can_connect() {break;}
            if !room.needs_recheck&&room.wants_socket()&&!active.contains_key(&room.id)&&retries.get(&room.id).is_none_or(SocketRetry::ready)&&room_current(&config.lock().unwrap(),room) {
                let id=room.id;generation+=1;let token=generation;
                let handle=sockets.spawn(room_socket::run(api.clone(),uid,id,token,tx.clone(),retries.remove(&id),watch.start(id)));
                active.insert(id,(token,handle));connecting+=1;
            }
        }
        // 状态查询按配置号占位，每批至多 50 间。代次已过期的同号请求不占用新房间的位置。
        let mut status_busy=status_tasks.values().flat_map(|(keys,_)|keys.iter().filter(|(source,generation)|cfg.room_generations.get(source)==Some(generation)).map(|key|key.0)).collect::<HashSet<_>>();
        while allowed&&statuses.len()<ROOM_STATUS_WORKERS {
            if let Some((sources,batch))=next_status(&rooms,&status_busy,&fallback,now()) {
                status_busy.extend(sources.iter().copied());let a=api.clone();
                let keys=sources.iter().map(|&source|(source,cfg.room_generations[&source])).collect::<Vec<_>>();task_generation+=1;let token=task_generation;
                let job_keys=keys.clone();
                let handle=statuses.spawn(async move {let response=if batch {a.room_base_info(&sources).await}
                    else {a.get(LIVE,"/room/v1/Room/room_init",&[("id",sources[0].to_string())]).await};(token,job_keys,batch,std::time::Instant::now(),response)});
                status_tasks.insert(token,(keys,handle));
            }else{break;}
        }
        let mut poll_busy=poll_tasks.values().map(|(room,_)|room.id).collect::<HashSet<_>>();
        while allowed&&polls.len()<ROOM_POLL_WORKERS {
            let Some(index)=next_poll(&rooms,&poll_busy,now(),&config.lock().unwrap())else{break;};
            let mut room=rooms[index].clone();poll_started(&mut rooms,room.id);poll_busy.insert(room.id);
            // 仅快照中的到期时间归零，标记本次实际查询的类别，避免另一种计时器被重置。
            let time=now();if room.next<=time {room.next=0;}if room.red_next<=time {room.red_next=0;}
            let a=api.clone();let sender=work.clone();let current=config.clone();let job_room=room.clone();task_generation+=1;let token=task_generation;
            let handle=polls.spawn(async move {let result=poll_room(&a,&job_room,&sender,&current).await;(token,job_room,result)});
            poll_tasks.insert(token,(room,handle));
        }
        let time=now();
        while let Some(done)=history_job.take().or_else(||history.try_join_next()){
            let (sent_at,response)=done.context("天选中奖记录查询任务异常")?;
            if let Err(e)=response {if !e.is::<LocalCancellation>() {log(view,format!("天选中奖历史查询：{e}"));}}
            if sent_at.is_some() {next_history=time+300;}
        }
        // 逐条补查和天选中奖历史各允许一个在途任务，两者可同时启动。前者只看账本，
        // 后者还要能确认对应房间的主播。历史任务尝试过发送时，从回收任务起等 5 分钟再查。
        // 无候选时至少等 5 秒再筛选。两条路径共用扫描入口，逐条补查仍在途时本轮都不派发。
        if cfg.result_check_enabled&&allowed&&result_jobs.is_empty()&&last_result_scan!=Some(time) {
            last_result_scan=Some(time);
            // 同一快照内复用待查下标，避免为中奖历史反复扫描未参与记录。
            let (pending,candidates)={
                let state=view.lock().unwrap();
                let pending=result_schedule.next(&cfg,&state,uid,time);
                let candidates=(history.is_empty()&&time>=next_history).then(||{
                    let rows=result_schedule.pending.iter().map(|&i|&state.records[i]);
                    award_history::candidates(rows,&rooms,uid,time)
                });
                (pending,candidates)
            };
            if let Some(candidates)=candidates {
                if !candidates.is_empty() {
                    history.spawn(award_history::recover(result_api(api,config),uid,candidates,results.clone()));
                }else{next_history=time+5;}
            }
            if let Some(row)=pending {
                result_jobs.spawn(query_result(result_api(api,config),row));
            }
        }
        refresh_rooms(&view,&rooms);
        watch.publish(view,&rooms,cfg.websocket_limit,&retries);
    }
    sockets.abort_all();while sockets.join_next().await.is_some(){};
    Ok(())
}
async fn queue_lotteries(room:&Room,kind:&'static str,mut values:Vec<Value>,work:&mpsc::Sender<Work>,config:&RuntimeConfig)->Result<()> {
    if !room_current(&config.lock().unwrap(),room){return Ok(());}
    // 在第一次等待有界队列容量之前冻结整批时间，后面的条目不能因排队而延期。
    let received_at=now();
    for value in &mut values {freeze_lottery_time(value,received_at);}
    for value in values {
        if !lottery_current(&config.lock().unwrap(),room,kind,&value){continue;}
        let permit=work.reserve().await.context("抽奖处理队列已关闭")?;
        // 队列满时可能跨过多次配置或直播状态变更；逐条核对，避免遗漏后面的开奖证据。
        if !lottery_current(&config.lock().unwrap(),room,kind,&value){continue;}
        permit.send(Work::Lottery{room:room.clone(),kind,value});
    }
    Ok(())
}
// 只合并近期成功入队的建档提示，不合并轮询唤醒、正式列表或中奖证据。
#[derive(Default)]
struct RecentHints {
    sent:HashMap<(u64,u64,&'static str,u64),u64>,
}
impl RecentHints {
    fn enqueue(&mut self,work:&mpsc::Sender<Work>,hint:Work,time:u64)->bool {
        let Work::Hint{room,kind,value}=&hint else {return false;};
        let Ok(Some(id))=result_identity(kind,room.id,value) else {return false;};
        let key=(room.generation,room.id,*kind,id);
        if self.sent.get(&key).is_some_and(|&at|time>=at&&time-at<5) {return true;}
        if !try_queue_hint(work,hint) {return false;}
        if self.sent.len()>=work.max_capacity() {
            self.sent.retain(|_,at|time>=*at&&time-*at<5);
            if self.sent.len()>=work.max_capacity() {self.sent.clear();}
        }
        self.sent.insert(key,time);
        true
    }
}
fn try_queue_hint(work:&mpsc::Sender<Work>,hint:Work)->bool {
    work.capacity()>work.max_capacity().div_ceil(4)&&work.try_send(hint).is_ok()
}
/// 只读取响应顶层的本人资格。字段缺失或为 null 时沿用本轮列表提供的值。
/// 明确否定时返回 false，其他无法识别的值返回未知，都不能被列表中的肯定覆盖。
fn viewer_fans(response: &Value, fallback: Option<bool>) -> Option<bool> {
    match &response["is_fansclub"] {
        Value::Null => fallback,
        Value::Bool(flag) => Some(*flag),
        Value::Number(n) => match n.as_u64() {
            Some(1) => Some(true),
            Some(0) => Some(false),
            _ => None,
        },
        Value::String(s) => match s.trim() {
            s if s == "1" || s.eq_ignore_ascii_case("true") => Some(true),
            s if s == "0" || s.eq_ignore_ascii_case("false") => Some(false),
            _ => None,
        },
        _ => None,
    }
}
// 有些响应只在请求参数中指定房间。若响应也给了房间号，各处都必须一致。
fn check_red_room(value: &Value, room: u64) -> Result<()> {
    for key in ["room_id", "roomid", "roomId"] {
        if let Some(id) = value.get(key) {
            ensure!(lottery_result::positive(id) == Some(room), "红包响应房间不匹配");
        }
    }
    Ok(())
}
// 失败退避可能比配置周期长，热更新不能从到期时间减去配置周期来反推完成时间。
#[derive(Clone,Copy,Debug)]
struct PollCompletion {time:u64,failed:bool}
impl PollCompletion {
    fn due(self,interval:u64)->u64 {
        self.time.saturating_add(if self.failed {interval.max(30)}else{interval})
    }
}
// 每类轮询单独上报。None 表示未执行或遇到共享冷却，沿用原计划。
// 成功值只表示是否发现活动，仍须核验参与条件。实际查询失败时单独延长该类的等待时间。
#[derive(Default)]
struct PollOutcome {anchor:Option<Result<bool>>,red:Option<Result<bool>>}
impl PollOutcome {
    fn schedule(&self,room:&mut Room,cfg:&Config,time:u64) {
        if matches!(self.red,Some(Ok(true))) {
            room.last_red=time;
            if room.idle {room.idle=false;room.status_next=0;}
        }
        // 在途期间的新提示只保留对应类别的立即查询，另一类仍须推进周期或错误退避。
        // 从本轮完成时起计算，失败时至少等 30 秒，原有周期更长则沿用更长的间隔。
        let interval=|seconds|if room.idle {cfg.idle_poll_seconds}else{seconds};
        if let Some(outcome)=self.anchor.as_ref().filter(|_|!room.anchor_hint) {
            let poll=PollCompletion{time,failed:outcome.is_err()};
            room.anchor_poll=Some(poll);
            room.next=poll.due(interval(cfg.poll_seconds));
        }
        if let Some(outcome)=self.red.as_ref().filter(|_|!room.red_hint) {
            // 失败保留上一次确认的状态，避免网络波动导致频繁断连。新提示优先于在途结果。
            if !cfg.offline_red {room.red_active=false;}
            else if let Ok(found)=outcome {room.red_active=*found;}
            let poll=PollCompletion{time,failed:outcome.is_err()};
            room.red_poll=Some(poll);
            room.red_next=if room.live==1||cfg.offline_red {poll.due(interval(room.red_interval(cfg)))}else{u64::MAX};
        }
    }
}
async fn poll_room(api:&Api,r:&Room,work:&mpsc::Sender<Work>,config:&RuntimeConfig)->PollOutcome {
    let mut result=PollOutcome::default();
    if !room_current(&config.lock().unwrap(),r){return result;}
    // 同一任务先查天选再查红包。仅过滤本地冷却拦截，真正触发冷却的那次错误仍需报告。
    let attempted=|outcome: &Result<bool>| !outcome.as_ref().is_err_and(|e|e.is::<CooldownActive>());
    if r.live==1&&r.next==0&&discovery_current(&config.lock().unwrap(),r,"anchor") {
        result.anchor=Some(async {
            let value=api.anchor_check(r.id).await?;
            let found=num(&value["id"])>0;
            if found {queue_lotteries(r,"anchor",vec![value],work,config).await?;}
            Ok(found)
        }.await).filter(attempted);
    }
    if r.red_next==0&&api.cooldown_seconds()==0&&(r.checked||r.live==1)&&discovery_current(&config.lock().unwrap(),r,"red") {
        result.red=Some(poll_red(api,r,work,config).await).filter(attempted);
    }
    result
}
async fn poll_red(api:&Api,r:&Room,work:&mpsc::Sender<Work>,config:&RuntimeConfig)->Result<bool> {
    let red=api.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList",&[("room_id",r.id.to_string())]).await?;
    if !room_current(&config.lock().unwrap(),r){return Ok(false);}
    check_red_room(&red,r.id)?;
    let fans=viewer_fans(&red,None);
    let mut list=red_rows(red)?;
    // 局部空占位不能挤占批次名额或丢掉同批的开奖证据。全为空占位仍按结构异常退避。
    if list.iter().any(Value::is_object) {list.retain(|v|!v.is_null());}
    let time=now();
    prioritize_red_rows(&mut list,r.id,time);
    for v in &mut list {
        ensure!(v.is_object(),"红包列表结构未知");
        v["_fans"]=json!(fans);
    }
    // 这里的布尔值只管唤醒和调频，截止时间未知仍可能有活动。过期、已开奖和跨房条目不计入。
    // 整批仍会入队，消费端在查账前剔除身份冲突的条目，其余条目可能含有已参与或中奖证据。
    let found=discovery_current(&config.lock().unwrap(),r,"red")&&list.iter().any(|value| {
        red_active_candidate(value,r.id,time)
    });
    queue_lotteries(r,"red",list,work,config).await?;
    Ok(found)
}
fn red_active_candidate(value:&Value,room:u64,time:u64)->bool {
    let end=policy::end_at_at(value,time);
    matches!(result_identity("red",room,value),Ok(Some(_)))&&num(&value["lot_status"])!=2
        &&(end==0||end>time)&&!lottery_result::has_winners("red",value)
}
fn prioritize_red_rows(list:&mut Vec<Value>,room:u64,time:u64) {
    dedup_red_rows(list,room);
    // 同编号的不同状态必须按原顺序处理；同组使用最早的可参与截止时间。
    let mut deadlines=HashMap::<u64,u64>::new();
    for value in list.iter() {
        if red_active_candidate(value,room,time)&&!server_joined("red",value) {
            let id=result_identity("red",room,value).ok().flatten().unwrap();
            let end=policy::end_at_at(value,time);
            let end=if end==0 {u64::MAX}else{end};
            deadlines.entry(id).and_modify(|old|*old=(*old).min(end)).or_insert(end);
        }
    }
    list.sort_by_cached_key(|value| match result_identity("red",room,value).ok().flatten().and_then(|id|deadlines.get(&id)) {
        Some(&end)=>(0,end),None=>(1,0),
    });
    list.truncate(100);
}
// 每个有效编号只和上一次保留的同号条目比较。内容相同才折叠，状态变化和开奖证据按原顺序保留。
// 无法确认身份的条目留给消费端处理，避免用零值把互不相关的条目合并。
fn dedup_red_rows(rows:&mut Vec<Value>,room:u64) {
    if rows.len()<2 {return;}
    let mut seen=HashMap::with_capacity(rows.len());
    let mut kept=0;
    for i in 0..rows.len() {
        if let Ok(Some(id))=result_identity("red",room,&rows[i]) {
            if let Some(&prior)=seen.get(&id) {
                if rows[prior]==rows[i] {continue;}
            }
            seen.insert(id,kept);
        }
        if kept!=i {rows.swap(kept,i);}
        kept+=1;
    }
    rows.truncate(kept);
}
/// A popped or manually cancelled plan must disappear from the display before any network or
/// ledger path runs. Keeping this as a scope guard covers every early `?`/`return` in refresh_join.
struct PlannedTimeGuard(ResultKey);
impl PlannedTimeGuard {
    fn clear(key: ResultKey) -> Self {
        crate::record::set_planned_time(key, None);
        Self(key)
    }
}
impl Drop for PlannedTimeGuard {
    fn drop(&mut self) {
        crate::record::set_planned_time(self.0, None);
    }
}
// 按账本键和原开奖时间确认请求仍有效，再重新核对房间和活动。
// 手动请求可以跳过自动参与开关和直播状态限制，仍须通过时间、关键词、费用和资格检查。
async fn refresh_join(req:ManualJoin,manual:bool,api:&Api,cfg:&RuntimeConfig,uid:u64,ledger:&mut Ledger,view:&Shared,stop:&Arc<AtomicBool>)->Result<()> {
    let _planned_time = PlannedTimeGuard::clear(req.key);
    let ResultKey { uid: owner, room: room_id, red, id } = req.key;
    ensure!(owner==uid,"记录不属于当前账号");
    let kind=req.key.kind();
    let mut entry=ledger.entry(uid,room_id,kind,id)?;
    let row=entry.previous().context("活动记录已移除")?;
    ensure!(matches!(row.status.as_str(),"found"|"skipped")&&row.end==req.end&&row.end>now(),"活动已变化、已提交或已结束");
    let mut room=Room::new(req.source);room.generation=req.generation;
    {let current=cfg.lock().unwrap();
        ensure!(room_current(&current,&room),"房间已移除");
        ensure!(manual||timing::enabled(&current,red),"自动参与已关闭");
    }
    let api=api.before(req.end);
    let status=api.get(LIVE,"/room/v1/Room/room_init",&[("id",req.source.to_string())]).await?;
    let received=std::time::Instant::now();
    let info=room_info(&status)?;
    ensure!(publish_room_identity_at(cfg,&mut room,&info,received)&&room.generation==req.generation&&info.id==room_id,"房间身份已变化");
    api.record_room(info.id,info.anchor,info.live,received);
    ensure!(manual||info.live==1||(red&&cfg.lock().unwrap().offline_red),"房间已下播");
    room.manual=manual;
    apply_room_info(&mut room,info,&cfg.lock().unwrap(),now());
    if room.name.is_empty() {room.name.clone_from(&row.info.host);}
    let value=if red {
        active_red(&api,room_id,id).await?
    }else{api.anchor_check(room_id).await?};
    ensure!(result_identity(kind,room_id,&value)?==Some(id),"已换场或活动不存在");
    handle_entry(&api,cfg,uid,&room,kind,id,value,&mut entry,view,stop).await
}
#[cfg(test)]
async fn handle_lottery(api:&Api,cfg:&RuntimeConfig,uid:u64,r:&Room,kind:&str,v:Value,ledger:&mut Ledger,view:&Shared,stop:&Arc<AtomicBool>)->Result<()> {
    if !room_current(&cfg.lock().unwrap(),r){return Ok(());}
    let Some(id)=result_identity(kind,r.id,&v)? else {return Ok(());};
    let mut entry=ledger.entry(uid,r.id,kind,id)?;
    handle_entry(api,cfg,uid,r,kind,id,v,&mut entry,view,stop).await
}
/// 轮询、定时参与和手动参与在此汇合。先处理既有提交与开奖证据，再决定是否需要新增关注或参与。
/// 持有同一账本条目直到本轮处理结束，避免其他来源的消息在查账和保存之间改变防重状态。
async fn handle_entry(api:&Api,cfg:&RuntimeConfig,uid:u64,r:&Room,kind:&str,id:u64,mut v:Value,ledger:&mut LedgerEntry<'_>,view:&Shared,stop:&Arc<AtomicBool>)->Result<()> {
    // 先丢弃旧房间代次，再检查防重；已提交或结果未知的记录不因重新发现而再次参与。
    if !lottery_current(&cfg.lock().unwrap(),r,kind,&v)||stop.load(Ordering::Relaxed){return Ok(());}
    if let Some(old)=ledger.previous().filter(|row|submitted(&row.status)){
        let missing_end=old.end==0 && (old.status=="joined" || (old.status=="result_unknown" && (old.info.joined_before_expiry||server_joined(kind,&v))));
        if old.awaiting_result() || missing_end || (old.status=="rejected" && server_joined(kind,&v)) {
            extend_follow(ledger,r,kind,&v,old.end.max(policy::end_at(&v)),view,id);
        }
        // 已参与的红包即使还没有名单，列表也可能首次提供类型。
        if missing_end||kind=="red"||lottery_result::has_winners(kind,&v)||server_joined(kind,&v) {apply_entry_result(ledger,&v,view,cfg)?;}
        return Ok(());
    }
    let previous=ledger.previous().cloned();
    let mut info=crate::lottery_info::LotteryInfo::capture(kind,&r.name,&v);
    let mut awards=if kind=="red" {crate::lottery_info::filter_awards(&v)} else {String::new()};
    let list_end=policy::end_at(&v);
    let ended=num(&v["lot_status"])==2 || (list_end>0 && list_end<=now());
    let mut red_verified=false;
    if kind=="red"&&!ended&&num(&v["user_status"])!=1&&!lottery_result::has_winners(kind,&v)&&(r.manual||{
        let current=cfg.lock().unwrap();current.auto_red&&red_scope_block(&current,r).is_none()
    }) {
        // 只为可能参与的活动查询详情。空详情与返回其他场次、请求失败分开处理。
        let detail_api=if list_end>0&&!r.manual {api.before(list_end.min(previous.as_ref().map(|row|row.end).filter(|end|*end>0).unwrap_or(list_end)))}else{api.clone()};
        let response=detail_api.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo",&[("room_id",r.id.to_string()),("lot_id",id.to_string())]).await;
        if !room_current(&cfg.lock().unwrap(),r){return Ok(());}
        if stop.load(Ordering::Relaxed){return Ok(());}
        if let Ok(detail)=&response {check_red_room(detail,r.id)?;}
        let verified=match response {
            Ok(detail) if empty_red_detail(&detail) && crate::lottery_info::captain_pool(&v).is_some() => {
                if !r.manual&&!discovery_current(&cfg.lock().unwrap(),r,kind){return Ok(());}
                refresh_captain(&detail_api,r.id,id,&v).await.context("舰长红包详情为空，活动列表复核失败")
            }
            other=>other.and_then(|detail| red_detail(detail,id,v["_fans"].as_bool())),
        };
        let observed=verified.as_ref().map_or(&v,|(fresh,_)|fresh);
        if !lottery_current(&cfg.lock().unwrap(),r,kind,observed)||stop.load(Ordering::Relaxed){return Ok(());}
        let (mut fresh,fans)=match verified {
            Ok(data)=>data,
            Err(e)=>{
                // 尚未提交参与，保留可用的展示资料和跳过原因，下轮重新发现时仍有机会核实。
                if let Some(old)=&previous { info.fill_missing(&old.info); }
                let end=previous.as_ref().map(|o|o.end).filter(|t|*t>0).unwrap_or(list_end);
                let row=Record{uid,room:r.id,kind:kind.into(),id,title:"人气红包".into(),status:"found".into(),detail:String::new(),end,updated:now(),info};
                if previous.is_none(){notify_discovery(&row,cfg,view);}
                return skip_row(ledger,view,row,previous.as_ref(),e.context("红包详情未确认，未提交，下次发现时复查"));
            }
        };
        // 详情完全省略时间字段时才沿用已换算的列表截止时间，复用时清除服务端时钟影响。
        if !has_time(&fresh)&&list_end>0 {fresh["end_time"]=json!(list_end);fresh["current_time"]=json!(0);fresh["current_timestamp"]=json!(0);}
        v=fresh;
        check_red_room(&v,r.id)?;
        ensure!(result_identity(kind,r.id,&v)?==Some(id),"红包详情身份不匹配");
        red_verified=true;
        // 同场次详情优先，稀疏详情沿用本轮列表，不能依赖历史中的展示摘要。
        let detail_awards=crate::lottery_info::filter_awards(&v);
        if !detail_awards.is_empty(){awards=detail_awards;}
        v["_fans"]=json!(fans);
        let mut matched_info=crate::lottery_info::LotteryInfo::capture(kind,&r.name,&v);
        matched_info.fill_missing(&info);
        info=matched_info;
    }
    let title=if kind=="anchor"{text(&v["award_name"])}else{"人气红包"};
    let mut row=Record{uid,room:r.id,kind:kind.into(),id,title:title.chars().take(300).collect(),status:"found".into(),detail:String::new(),end:policy::end_at(&v),updated:now(),info};
    // 先固定本轮筛选条件。历史信息只补充展示，不能改变发送前复核使用的关键词。
    let mut filter_title=if kind=="red" {red_filter_title(row.display_title(),&awards)} else {title.to_owned()};
    if let Some(previous)=&previous{row.info.fill_missing(&previous.info);}
    // 有效的列表时间和历史时间只可缩短新截止时间。新时间未知时，仅服务端确认已参与的记录
    // 可恢复原有截止时间，避免拿旧时间为未提交的活动放行。
    let follow_end=row.end.max(list_end).max(previous.as_ref().map_or(0,|old|old.end));
    if list_end>0 {row.end=row.end.min(list_end);}
    if let Some(previous)=&previous{if previous.end>0&&(row.end>0||server_joined(kind,&v)){row.end=if row.end==0 {previous.end} else {row.end.min(previous.end)};}}
    let title=filter_title.as_str();
    let joined=server_joined(kind,&v);
    let has_winners=lottery_result::has_winners(kind,&v);
    if joined||has_winners {
        ensure!(result_identity(kind,r.id,&v)?==Some(id),"抽奖身份不匹配");
    }
    if joined {
        // 恢复已参与记录时可延长同一目标的既有取关任务。没有本程序新增关注的时间就不能新建任务。
        extend_follow(ledger,r,kind,&v,follow_end,view,id);
        row.status="joined".into();row.detail="服务端确认已参与，恢复结果跟踪".into();
    }
    if has_winners {
        if let Some(change)=apply_draw(&mut row,&v,view) {
            return commit_result(ledger,row,change,view,cfg);
        }
    }
    if joined {
        return commit_joined(ledger,row,view);
    }
    if previous.is_none()&&!ended&&!has_winners {notify_discovery(&row,cfg,view);}
    if ended||has_winners||row.end<=now()||num(&v["lot_status"])==2{
        row.status="ended".into();row.detail="已结束或结束时间未知".into();
        // 结束列表不再补查详情，保留当时的条件和跳过说明。已参与和中奖证据已在上方处理。
        if let Some(old)=previous.as_ref().filter(|old|kind=="red"&&matches!(old.status.as_str(),"skipped"|"ended")) {
            if !old.info.requirement.is_empty() {row.info.requirement.clone_from(&old.info.requirement);}
            if !old.detail.is_empty() {row.detail.clone_from(&old.detail);}
        }
        if changed_skip(previous.as_ref(),&row) {room_log(view,LogEvent::Ended,row.room,&row.info.host,format_args!("抽奖 {id} · {}",row.detail));}
        ledger.put(row)?;return Ok(());
    }
    if let Err(e)=write_guard(cfg,r,kind,title,row.end,false,&v) {return skip_row(ledger,view,row,previous.as_ref(),e);}
    // 开关可能在列表读取后才启用。必须等本场核实完成才能继续。
    if kind=="red"&&!red_verified {return skip_row(ledger,view,row,previous.as_ref(),anyhow::anyhow!("等待下一轮核实红包详情"));}
    let api=api.before(row.end);
    let check=if kind=="anchor"{policy::anchor_free(&v)}else{policy::red_free(&v,v["_fans"]==true)};
    let needs_follow=match check{Ok(f)=>f,Err(e)=>{return skip_row(ledger,view,row,previous.as_ref(),e.into());}};
    let mut followed_now=false;
    let mut checked_target=None;
    if needs_follow{
        // 红包可能要求关注主播，也可能要求关注发包人，先确定目标再查关注关系。
        let follows_anchor=kind=="anchor"||requires_anchor(&v);
        let target=match if follows_anchor{Ok(r.anchor)}else{sender_id(&v)} {
            Ok(n) if n>0&&n!=uid=>n,
            _=>return skip_row(ledger,view,row,previous.as_ref(),anyhow::anyhow!("关注目标缺失、冲突或为本人")),
        };
        checked_target=Some(target);
        let relation=api.get(MAIN,"/x/relation",&[("fid",target.to_string())]).await;
        let already=match relation.and_then(|data| relation_status(&data,target)) {
            Ok(flag)=>flag,Err(e)=>return skip_row(ledger,view,row,previous.as_ref(),e),
        };
        if already {
            ledger.track_follow(target,follow_end,None).with_context(||format!("延长 UID {target} 取关期限失败，已暂停自动取关，请手动核对"))?;
        } else {
            // 已有未确认回执时，自动轮询不能重复关注。只有用户主动参与且已查明没有关注时才允许新尝试。
            let reviewing=ledger.needs_review(target)?;
            if reviewing {
                if !r.manual {return skip_row(ledger,view,row,previous.as_ref(),anyhow::anyhow!("关注 UID {target} 的回执未确认，请核对后手动参与"));}
            }
            // 已确认旧关注不存在，不能让上一次的任务误删新关注。
            ledger.forget_follow(target)?;
            if let Err(e)=write_guard(cfg,r,kind,title,row.end,true,&v) {return skip_row(ledger,view,row,previous.as_ref(),e);}
            if stop.load(Ordering::Relaxed){return skip_row(ledger,view,row,previous.as_ref(),LocalCancellation("监控已暂停").into());}
            let follow_api=guarded_api(&api,cfg,r,kind,title,row.end,true,&v);
            let (follow_api,created)=auto_unfollow::observe_send(&follow_api,cfg);
            let started=Arc::new(AtomicBool::new(false));
            let follow_api=follow_api.with_write_started(started.clone());
            // 预登记失败时不得发送。手动重试沿用原核对项，未发送或被拒时也不能替旧请求结案。
            if !reviewing {ledger.review_follow(target,now()).with_context(||format!("无法保存 UID {target} 关注核对项，未发送关注请求"))?;}
            let followed=if kind=="red"&&!follows_anchor {
                follow_api.post(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/FollowSender",&[("uid",uid.to_string()),("target_uid",target.to_string()),("room_id",r.id.to_string()),("spm_id","444.8.tab.envelopes_follow".into()),("jump_from","".into()),("session_id","".into())]).await
            }else{follow_api.post(MAIN,"/x/relation/modify",&[("fid",target.to_string()),("act","1".into()),("re_src","11".into())]).await};
            if let Err(e)=followed {
                if started.load(Ordering::Relaxed) && !e.is::<crate::api::FollowRejected>() {
                    return skip_row(ledger,view,row,previous.as_ref(),e.context(format!("关注 UID {target} 回执未知，请手动核对，不自动重发或取关")));
                }
                if !reviewing {ledger.resolve_follow(target)?;}
                return skip_row(ledger,view,row,previous.as_ref(),e);
            }
            // 收到关注成功回执后，若发送时启用了自动取关，就在复核前登记。后续取消参与也会保留该任务。
            let created=created.load(Ordering::Relaxed);
            ledger.confirm_follow(target,follow_end,created).with_context(||ReceiptSaveFailed(format!("已关注 UID {target}，无法完成关注登记，请手动核对")))?;
            room_log(view,LogEvent::Follow,r.id,&r.name,format_args!("抽奖 {id} 已完成关注 UID {target}{}",if created>0 {"，已登记结束后取关"}else{""}));
            followed_now=true;
        }
    }
    if stop.load(Ordering::Relaxed){return skip_row(ledger,view,row,previous.as_ref(),LocalCancellation("监控已暂停").into());}
    if needs_follow {
        // 查关系和新增关注都可能耗时。即使原本就已关注，也要重新核对场次与条件，
        // 若期间已经参与或开奖，则按最新证据更新账本并结束本轮。
        let fresh=match recheck_after_relation(&api,r.id,kind,id,&v).await {
            Ok(value)=>value,
            Err(e)=>return skip_row(ledger,view,row,previous.as_ref(),e.context("参与前复核失败")),
        };
        if !room_current(&cfg.lock().unwrap(),r){return Ok(());}
        let end=policy::end_at(&fresh);
        // 参与取较早期限，取关等到较晚期限。复核提前返回中奖或已参与时也要核对目标并续期。
        if end>follow_end && follow_target(r,kind,&fresh).is_ok_and(|target|target==checked_target) {
            extend_follow(ledger,r,kind,&fresh,end,view,id);
        }
        if end>0 {row.end=row.end.min(end);}
        let joined=server_joined(kind,&fresh);
        if joined||lottery_result::has_winners(kind,&fresh) {
            if joined {row.status="joined".into();row.detail="服务端确认已参与".into();}
            if let Some(change)=apply_draw(&mut row,&fresh,view) {
                return commit_result(ledger,row,change,view,cfg);
            }
            if joined {return commit_joined(ledger,row,view);}
            return skip_row(ledger,view,row,previous.as_ref(),LocalCancellation("活动已结束").into());
        }
        if kind=="red" {
            filter_title=match rechecked_red_title(&mut row,&fresh,&awards) {
                Ok(title)=>title,
                Err(e)=>return skip_row(ledger,view,row,previous.as_ref(),e),
            };
        }
        v=fresh;
    }
    let title=filter_title.as_str();
    if now()>=row.end{return skip_row(ledger,view,row,previous.as_ref(),LocalCancellation("抽奖已结束，取消请求").into());}
    if let Err(e)=write_guard(cfg,r,kind,title,row.end,false,&v) {return skip_row(ledger,view,row,previous.as_ref(),e);}
    // 先持久化 uncertain，再尝试参与。首次保存失败就不会发送，崩溃或回执保存失败时，
    // 留下的这条记录也能阻止自动重提。只在明确没有开始发送时才可改回 skipped。
    row.status="uncertain".into();row.detail="请求可能已发送，等待确认".into();ledger.put(row.clone())?;
    let write_started=Arc::new(AtomicBool::new(false));
    let api=guarded_api(&api.before(row.end),cfg,r,kind,title,row.end,kind=="anchor"&&followed_now,&v).with_write_started(write_started.clone());
    let result=if kind=="anchor"{api.join_anchor(r.id,id,followed_now).await}
    else{api.join_red(uid,r.anchor,r.id,id).await};
    let event=finish_join(&mut row,result,write_started.load(Ordering::Relaxed));
    if row.status=="skipped" {let reason=std::mem::take(&mut row.detail);return skip_row_event(ledger,view,row,previous.as_ref(),reason,event);}
    let key=crate::notification::RecordId::new(&row);
    let verification_required = row.status == "rejected" && row.detail.contains("错误码 -352");
    let (notice,label)=match row.status.as_str(){
        "joined"=>(crate::notification::Kind::Joined(key),"参与成功"),
        "rejected" if verification_required => (crate::notification::Kind::Verification(key),"需要完成 B 站验证"),
        "rejected"=>(crate::notification::Kind::Failed(key),"参与被拒绝"),
        _=>(crate::notification::Kind::Failed(key),"参与待确认"),
    };
    let room=row.room;
    let message=if verification_required {
        room_notice_message(view,room,&row.info.host,format_args!("{} · 平台返回 -352。点击打开直播间手动完成验证；助手不会读取或重放验证令牌，本次请求不会自动重试。",row.display_title()))
    } else {
        room_notice_message(view,room,&row.info.host,format_args!("{} · {}",row.display_title(),row.detail))
    };
    let log_message=room_message(view,room,&row.info.host,format_args!("抽奖 {id} · {label} · {} · {}",row.display_title(),row.detail));
    // 先保存最终回执，再发布该次参与的日志和通知，避免保存失败时提前报告成功。
    ledger.put(row).with_context(||ReceiptSaveFailed(format!("{log_message}，已保留防重记录")))?;
    view.lock().unwrap().room_event(event,room,&log_message);
    let config=cfg.lock().unwrap().clone();
    crate::notification::enqueue(&mut view.lock().unwrap(),&config,notice,label,message);Ok(())
}
// 通过查询恢复的参与状态只记日志，避免把过去的提交再次当作本次参与成功来通知。
fn commit_joined(ledger:&mut LedgerEntry<'_>,row:Record,view:&Shared)->Result<()> {
    let room=row.room;
    let message=room_message(view,room,&row.info.host,format_args!("抽奖 {} · {}",row.id,row.detail));
    ledger.put(row).with_context(||ReceiptSaveFailed(message.clone()))?;
    view.lock().unwrap().room_event(LogEvent::Join,room,&message);
    Ok(())
}
fn notify_discovery(row:&Record,cfg:&RuntimeConfig,view:&Shared){
    let detail=format!("{} · {}",if row.kind=="anchor"{"天选"}else{"红包"},row.display_title());
    let message=room_notice_message(view,row.room,&row.info.host,&detail);
    let log_message=room_message(view,row.room,&row.info.host,&detail);
    view.lock().unwrap().room_event(LogEvent::Discovery,row.room,&format!("发现抽奖 {} · {log_message}",row.id));
    let config=cfg.lock().unwrap().clone();
    let key=crate::notification::RecordId::new(row);
    let kind=if key.red {crate::notification::Kind::RedDiscovery(key)}else{crate::notification::Kind::Discovery(key)};
    crate::notification::enqueue_with_image(&mut view.lock().unwrap(),&config,kind,"发现新抽奖",message,row.info.prize_image_url.clone());
}
// 只将可识别的开场消息登记为发现。红包内外层有冲突编号时放弃提示，缺失字段可从内层补齐。
fn socket_hint(room:&Room,cmd:&str,raw:&Value)->Option<Work> {
    let kind=match cmd {
        "ANCHOR_LOT_START"=>"anchor",
        "POPULARITY_RED_POCKET_START"|"POPULARITY_RED_POCKET_V2_START"|"POPULARITY_RED_POCKET_NEW"=>"red",
        _=>return None,
    };
    let mut value=raw.clone();
    if kind=="red" {
        for name in ["lot_info","lotInfo"] {
            if let Some(inner)=raw.get(name).filter(|v|v.is_object()) {
                let outer_id=result_identity(kind,room.id,&value).ok()?;
                let inner_id=result_identity(kind,room.id,inner).ok()?;
                if outer_id.is_some()&&inner_id.is_some()&&outer_id!=inner_id {return None;}
                for (k,v) in inner.as_object()? {value.as_object_mut()?.entry(k).or_insert_with(||v.clone());}
            }
        }
    }
    result_identity(kind,room.id,&value).ok()??;
    freeze_lottery_time(&mut value,now());
    Some(Work::Hint{room:room.clone(),kind,value})
}
fn id_fields(kind:&str)->&'static [&'static str] {
    if kind=="anchor" {&["id"]} else {&["lot_id","lottery_id","lotteryId","id"]}
}
/// 所有出现的房间字段都须指向目标房间，活动编号也必须为有效且一致的正整数。
/// 完全省略活动编号返回 `Ok(None)`，由具体来源判断能否补齐。非法值直接返回错误。
fn result_identity(kind:&str,room:u64,v:&Value)->Result<Option<u64>> {
    ensure!(v.is_object(),"开奖响应结构未知");
    for key in ["room_id","roomid","roomId"] {
        if let Some(value)=v.get(key) {
            ensure!(lottery_result::positive(value)==Some(room),"开奖结果房间不匹配");
        }
    }
    let mut id=None;
    for key in id_fields(kind) {
        if let Some(value)=v.get(*key) {
            let n=lottery_result::positive(value).context("开奖响应ID无效")?;
            ensure!(id.is_none()||id==Some(n),"开奖响应ID冲突");
            id=Some(n);
        }
    }
    Ok(id)
}
// 只有按红包编号发起的补查才能从请求补回缺失编号。按房间查到的天选必须自行证明仍是原场次。
fn bind_result(row:&Record,v:&mut Value)->Result<()> {
    match result_identity(&row.kind,row.room,v)? {
        Some(id)=>ensure!(id==row.id,"开奖响应ID不匹配"),
        None if row.kind=="red"=>v["lot_id"]=json!(row.id),
        None=>anyhow::bail!("天选未返回原抽奖ID"),
    }
    Ok(())
}
fn apply_result(ledger:&mut Ledger,uid:u64,room:u64,kind:&str,v:&Value,view:&Shared,config:&RuntimeConfig)->Result<()> {
    let id=match result_identity(kind,room,v) {
        Ok(Some(id))=>id,
        Ok(None)=>return Ok(()),
        Err(e)=>{room_log(view,LogEvent::Always,room,"",format_args!("开奖响应已忽略：{e}"));return Ok(());}
    };
    let mut entry=ledger.entry(uid,room,kind,id)?;
    // 两个队列同时有数据时结果可能先到。仅明确的本人中奖证据可以独立建账，
    // 名单不完整时仍可确认本人中奖。没有本人证据时不创建记录，后到的发现仍走正常核验。
    if entry.previous().is_none() && uid>0 && room>0 && matches!(kind,"anchor"|"red") {
        let host=view.lock().unwrap().room_host(room).to_owned();
        let title=if kind=="red" {"人气红包"} else {text(&v["award_name"])};
        let mut row=Record{uid,room,kind:kind.into(),id,title:title.chars().take(300).collect(),status:"found".into(),
            detail:String::new(),end:policy::end_at(v),updated:now(),info:crate::lottery_info::LotteryInfo::capture(kind,&host,v)};
        if let Some(Change::Won)=lottery_result::apply(&mut row,v) {
            lottery_result::log_draw(&row,v,view);
            return commit_result(&mut entry,row,Change::Won,view,config);
        }
        return Ok(());
    }
    apply_entry_result(&mut entry,v,view,config)
}
fn apply_draw(row:&mut Record,raw:&Value,view:&Shared)->Option<Change> {
    let change=lottery_result::apply(row,raw);
    // 名单日志和本人结果分开判断。即使本人状态未变，仍可按日志设置展示这次收到的名单。
    lottery_result::log_draw(row,raw,view);
    change
}
fn apply_entry_result(ledger:&mut LedgerEntry<'_>,v:&Value,view:&Shared,config:&RuntimeConfig)->Result<()> {
    let Some(previous)=ledger.previous() else{return Ok(());};
    let mut row=previous.clone();
    // 接口明确确认已参与时，可把提交结果未知或先前收到拒绝的记录恢复为待查状态。
    // 同一响应还可能包含名单，优先一次保存判奖结果。只补齐展示字段时也需落盘。
    let recovered=matches!(row.status.as_str(),"uncertain"|"rejected")&&server_joined(&row.kind,v);
    if recovered {
        row.status="joined".into();row.detail="服务端确认已参与，恢复结果跟踪".into();
        if row.end==0 {row.end=policy::end_at(v);}
    }
    // 同场时间可以晚于参与证据到达。仅恢复因缺时间退出的记录，截止仍从原开奖时刻计算。
    if row.end==0 && (row.status=="joined" || (row.status=="result_unknown" && (row.info.joined_before_expiry||server_joined(&row.kind,v)))) {
        row.end=policy::end_at(v);
        if row.end>0 && row.status=="result_unknown" {
            row.info.joined_before_expiry=true;
            if now()<row.result_deadline() {
                row.status="joined".into();row.detail="已补齐开奖时间，恢复结果跟踪".into();
                row.info.joined_before_expiry=false;
            } else {row.detail="开奖已满24小时，已停止主动补查；结果未知，请手动核对官方记录".into();}
        }
    }
    if let Some(change)=apply_draw(&mut row,v,view) {commit_result(ledger,row,change,view,config)?;}
    else if recovered {commit_joined(ledger,row,view)?;}
    else if matches!(row.status.as_str(),"found"|"skipped") && lottery_result::draw_observed(&row.kind,v) {
        // 保留跳过原因，不猜测开奖时间。
        if row.status=="found" {row.detail="已收到获奖名单，活动已结束".into();}
        row.status="ended".into();
        ledger.put(row)?;
    }
    else if row.info!=previous.info||row.end!=previous.end {ledger.put(row)?;}
    Ok(())
}
// 先持久化判奖变化。只有首次进入中奖状态才发通知，补齐个人奖品明细时只更新日志。
fn commit_result(ledger:&mut LedgerEntry<'_>,row:Record,change:Change,view:&Shared,config:&RuntimeConfig)->Result<()> {
    let room=row.room;
    let message=room_notice_message(view,room,&row.info.host,format_args!("{} · {}",row.display_title(),row.detail));
    let log_message=room_message(view,room,&row.info.host,format_args!("抽奖 {} · {} · {}",row.id,row.display_title(),row.detail));
    let key=crate::notification::RecordId::new(&row);
    let image_url=row.info.prize_image_url.clone();
    ledger.put(row).with_context(||ReceiptSaveFailed(log_message.clone()))?;
    match change {
        Change::Won=>{
            view.lock().unwrap().room_event(LogEvent::Win,room,&format!("中奖：{log_message}"));
            let cfg=config.lock().unwrap().clone();
            crate::notification::enqueue_with_image(&mut view.lock().unwrap(),&cfg,crate::notification::Kind::Win(key),"中奖提醒",message,image_url);
        }
        Change::PrizeUpdated=>view.lock().unwrap().room_event(LogEvent::Win,room,&format!("中奖明细更新：{log_message}")),
        Change::Lost=>view.lock().unwrap().room_event(LogEvent::Ended,room,&log_message),
    }
    Ok(())
}
/// 在详情列表中定位候选项，只比较可解析的非零编号。选中后仍由 `result_identity` 严格核验。
fn lottery_id(kind:&str,v:&Value)->Result<u64>{
    let keys=id_fields(kind);
    let mut id=0;
    for key in keys{let n=num(&v[*key]);if n>0{ensure!(id==0||id==n,"抽奖ID字段冲突");id=n;}}
    Ok(id)
}
/// 防重范围比主动补查更广。明确拒绝、已判奖和补查过期的记录也阻止重提，
/// 其中只有 joined 和 uncertain 会进入主动补查候选集。
fn submitted(status:&str)->bool { SUBMITTED_STATUSES.contains(&status) }
// 两类活动的本人参与标记不同。红包的 lot_status 描述活动进度，不能代替本人的 user_status。
fn server_joined(kind:&str,v:&Value)->bool {
    (kind=="anchor"&&num(&v["status"])==2)||(kind=="red"&&num(&v["user_status"])==1)
}
fn follow_target(room:&Room,kind:&str,v:&Value)->Result<Option<u64>> {
    match kind {
        "anchor" if num(&v["require_type"])==1=>Ok(Some(room.anchor)),
        "red" if requires_anchor(v)=>Ok(Some(room.anchor)),
        "red" if num(&v["join_requirement"])==1=>sender_id(v).map(Some),
        _=>Ok(None),
    }
}
// 续期和判奖使用不同的身份字段。关注对象冲突或续期写入失败时提示核对，仍处理本人中奖证据。
fn extend_follow(entry:&LedgerEntry<'_>,room:&Room,kind:&str,v:&Value,end:u64,view:&Shared,id:u64) {
    if end<=now() {return;}
    if let Err(error)=follow_target(room,kind,v).and_then(|target| {
        let Some(target)=target.filter(|t|*t>0) else {return Ok(());};
        entry.track_follow(target,end,None).with_context(||format!("UID {target} 自动取关已暂停，拟延期至 {end}"))
    }) {
        room_log(view,LogEvent::Always,room.id,&room.name,format_args!("抽奖 {id} 未能延长取关期限，请手动核对关注对象：{error:#}"));
    }
}
// 已确定需要关注时，再用红包类型和关注标志区分主播与发包人。
fn requires_anchor(v:&Value)->bool {
    [3,5].contains(&num(&v["rp_type"]))||v["need_follow"]==true||num(&v["need_follow"])==1
}
// 发包人可能出现在多种结构中。忽略取不到正整数的字段，有效值必须一致。返回零时尚未确认目标。
fn sender_id(v:&Value)->Result<u64> {
    let mut uid=0;
    for field in [&v["sender_uinfo"]["uid"],&v["sender_info"]["uid"],&v["senderInfo"]["uid"],&v["sender_uid"]] {
        let candidate=num(field);
        if candidate>0 {ensure!(uid==0||uid==candidate,"红包发送人身份冲突");uid=candidate;}
    }
    Ok(uid)
}
// 遇到无法识别的关系时不能假定尚未关注。取关还要单独核验目标、关系类型和建立时间。
fn relation_status(data:&Value,target:u64)->Result<bool> {
    let following=match &data["attribute"] {
        n if n==0||n=="0"=>false,
        n if [1,2,6].contains(&num(n))=>true,
        _=>anyhow::bail!("关注关系异常或受限，已取消新增关注和参与"),
    };
    // 无关系时接口可能返回全零记录。只有明确未关注时，0 才是空目标占位值。
    ensure!(target>0 && data.get("mid").is_none_or(|mid|lottery_result::positive(mid)==Some(target)
        || (!following && (mid==0 || mid=="0"))),"关注关系目标不匹配");
    Ok(following)
}
fn red_filter_title(display_title:&str,awards:&str)->String {
    format!("人气红包 {display_title} {awards}")
}
// 复核以本次完整奖池为准。已知奖池消失或出现相互冲突的别名时等下一轮发现，
// 不拿旧奖品或已裁剪的历史摘要替代。无礼物列表的电池红包仍可按明确类型判断。
fn rechecked_red_title(row:&mut Record,fresh:&Value,old_awards:&str)->Result<String> {
    let mut pool=None;
    for key in ["awards","award_list","awardList"] {
        let Some(raw)=fresh.get(key).filter(|v|!v.is_null()) else {continue;};
        let gifts=raw.as_array().context("复核红包奖池格式未知，等待下次核实")?;
        if gifts.is_empty() {continue;}
        ensure!(pool.is_none_or(|other|other==gifts),"复核红包奖池冲突，等待下次核实");
        pool=Some(gifts);
        for gift in gifts {
            let a=text(&gift["gift_name"]).trim();let b=text(&gift["giftName"]).trim();
            ensure!(!a.is_empty()||!b.is_empty(),"复核红包奖品名称缺失，等待下次核实");
            ensure!(a.is_empty()||b.is_empty()||a==b,"复核红包奖品名称冲突，等待下次核实");
        }
    }
    let awards=crate::lottery_info::filter_awards(fresh);
    ensure!(old_awards.is_empty()||!awards.is_empty(),"复核红包奖池缺失，等待下次核实");
    let mut info=crate::lottery_info::LotteryInfo::capture("red",&row.info.host,fresh);
    // 先计算筛选文案，再补足展示字段，防止历史推断的红包类型影响本次参与。
    let title=red_filter_title(info.red_title().unwrap_or("人气红包"),&awards);
    info.fill_missing(&row.info);row.info=info;
    Ok(title)
}
// 只接受空数组，或至少带一个列表字段且列表均为空数组或 null 的对象。外层房间号由调用方核对。
// 非空列表即使没有匹配项也不走此分支，防止错号、重复或额外限制被当成详情缺失。
fn empty_red_detail(detail:&Value)->bool {
    if let Some(rows)=detail.as_array() {return rows.is_empty();}
    let Some(fields)=detail.as_object() else {return false;};
    fields.keys().any(|key|matches!(key.as_str(),"lot_info"|"list")) && fields.iter().all(|(key,v)|match key.as_str() {
        "lot_info"|"list"=>v.is_null()||v.as_array().is_some_and(Vec::is_empty),
        "room_id"|"roomid"|"roomId"|"is_fansclub"=>true,
        _=>false,
    })
}
// 本次列表必须能独立定位同一房间的唯一场次。本人资格也取自这次响应，不沿用上轮缓存。
async fn active_red(api:&Api,room:u64,id:u64)->Result<Value> {
    let list=api.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList",&[("room_id",room.to_string())]).await?;
    check_red_room(&list,room)?;
    let (mut item,fans)=red_detail(list,id,None)?;
    ensure!(result_identity("red",room,&item)?==Some(id),"红包列表身份不匹配");
    item["_fans"]=json!(fans);
    Ok(item)
}
fn same_red_conditions(old:&Value,fresh:&Value)->Result<()> {
    ensure!(fresh["rp_type"]==old["rp_type"]&&fresh["join_requirement"]==old["join_requirement"]&&requires_anchor(fresh)==requires_anchor(old)&&sender_id(fresh)?==sender_id(old)?,"红包类型、发包人或条件变化");
    if let Some(pool)=crate::lottery_info::captain_pool(old) {
        ensure!(crate::lottery_info::captain_pool(fresh)==Some(pool),"舰长红包奖池变化");
        ensure!(policy::end_at(fresh)>now(),"舰长红包已结束或截止时间未知");
    }
    Ok(())
}
// 部分上舰奖池只在活动列表中出现。继续参与前两轮都须独立确认免费、要求关注且仍在有效期内。
// 若第二轮已返回参与或开奖证据，直接交回调用方判定，避免用新的参与限制挡住结果恢复。
async fn refresh_captain(api:&Api,room:u64,id:u64,old:&Value)->Result<(Value,Option<bool>)> {
    let end=policy::end_at(old);
    ensure!(end>now() && old["join_requirement"]==1 && matches!(old["rp_type"].as_u64(),Some(0..=2|5)),"舰长红包时间、类型或关注条件未确认");
    policy::red_free(old,false)?;
    let fresh=active_red(&api.before(end),room,id).await?;
    if !server_joined("red",&fresh)&&!lottery_result::has_winners("red",&fresh) {
        same_red_conditions(old,&fresh)?;
        ensure!(num(&fresh["lot_status"])!=2,"舰长红包已结束");
        policy::red_free(&fresh,false)?;
    }
    let fans=fresh["_fans"].as_bool();
    Ok((fresh,fans))
}
// 关注关系处理完后重新读取天选或红包活动列表。若仍须参与，重新校验免费条件，
// 并检查天选奖品和资格、红包类型及关注对象是否与此前一致。
async fn recheck_after_relation(api:&Api,room:u64,kind:&str,id:u64,old:&Value)->Result<Value> {
    let fresh=if kind=="anchor" {api.anchor_check(room).await?} else {active_red(api,room,id).await?};
    ensure!(result_identity(kind,room,&fresh)?==Some(id),"活动已更换");
    if server_joined(kind,&fresh)||lottery_result::has_winners(kind,&fresh){return Ok(fresh);}
    ensure!(num(&fresh["lot_status"])!=2,LocalCancellation("活动已结束"));
    if kind=="anchor" {
        policy::anchor_free(&fresh)?;
        ensure!(fresh["award_name"]==old["award_name"]&&fresh["require_type"]==old["require_type"],"天选奖品或资格变化");
    }else{
        policy::red_free(&fresh,fresh["_fans"]==true)?;
        same_red_conditions(old,&fresh)?;
    }
    Ok(fresh)
}
// 接受裸数组或已知字段中的数组。显式空列表可表示当前没有活动，完全缺少列表字段则报告格式错误。
fn red_rows(mut raw:Value)->Result<Vec<Value>> {
    if let Value::Array(rows)=raw {return Ok(rows);}
    for key in ["lot_info","list"] {
        if let Some(Value::Array(rows))=raw.get_mut(key) {return Ok(std::mem::take(rows));}
    }
    if ["list","lot_info"].iter().any(|k|raw.get(*k).is_some())&&raw["list"].is_null()&&raw["lot_info"].is_null(){return Ok(Vec::new());}
    anyhow::bail!("红包列表结构未知")
}
// 详情必须唯一匹配请求的编号。即便重复项内容相同也拒绝，避免依赖列表顺序选择参与条件。
fn red_detail(detail:Value,id:u64,list_fans:Option<bool>)->Result<(Value,Option<bool>)> {
    let fans=viewer_fans(&detail,list_fans);
    let mut matched=None;
    for item in red_rows(detail)? {
        if lottery_id("red",&item)?==id {ensure!(matched.is_none(),"红包详情ID重复");matched=Some(item);}
    }
    Ok((matched.context("红包详情未匹配当前ID")?,fans))
}
// 这里只判断字段是否出现。显式空值或格式异常也会阻止沿用列表时间，随后由时间换算逻辑处理。
fn has_time(v:&Value)->bool {
    ["end_time","endTime","time","start_time","startTime","last_time","lastTime"].iter().any(|k|v.get(*k).is_some())
}
// 本地服务与纯状态测试覆盖热更新、别名、公平调度、队列背压、取消及补查截止边界。
#[cfg(test)]
#[path = "live_time_tests.rs"]
mod live_time_tests;

#[cfg(test)]mod tests{
    use super::*;
    mod parity { include!("lottery_parity_tests.rs"); }
    #[test]
    fn monitor_runs_during_synchronous_ledger_wait() -> Result<()> {
        run_background(async {
            let (begin, started) = tokio::sync::oneshot::channel();
            let (release, blocked) = std::sync::mpsc::channel();
            let monitor = async move {
                started.await?;
                // 确保监控至少经过一次独立唤醒，不能依赖账本线程继续轮询。
                tokio::time::sleep(Duration::from_millis(10)).await;
                release.send(())?;
                Ok(())
            };
            let worker = async move {
                begin.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(3))?;
                Ok(())
            };
            supervise_monitor(monitor, worker, &AtomicBool::new(false)).await
        })
    }
    // 消费端必须等到监控退出信号才返回错误。若监控失败时丢弃消费端，最终错误链就会缺少保存失败。
    #[tokio::test]
    async fn failed_monitor_waits_for_receipt_and_reports_both_errors() {
        let done = AtomicBool::new(false);
        let worker = async {
            while !done.load(Ordering::Relaxed) { tokio::task::yield_now().await; }
            anyhow::bail!("回执保存失败")
        };
        let result = supervise_monitor(async { anyhow::bail!("房间离线") }, worker, &done);
        let error = tokio::time::timeout(Duration::from_secs(3), result).await.unwrap().unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("房间离线") && message.contains("回执保存失败"));
    }
    // 本例用独立阻塞任务模拟迟迟不返回的系统调用。即使它尚未退出，也应按时拿到原业务错误。
    #[test]fn background_shutdown_does_not_wait_forever_for_started_blocking_io(){
        let (release,blocked)=std::sync::mpsc::channel();
        let (unblocked,exited)=std::sync::mpsc::channel();
        let (finished,completion)=std::sync::mpsc::channel();
        let thread=std::thread::spawn(move||{
            let result=run_background(async move {
                let (started,ready)=tokio::sync::oneshot::channel();
                tokio::task::spawn_blocking(move||{
                    let _=started.send(());
                    let _=blocked.recv_timeout(Duration::from_secs(10));
                    let _=unblocked.send(());
                });
                ready.await.context("blocking mock did not start")?;
                anyhow::bail!("completed business error")
            });
            let _=finished.send(result);
        });
        let result=completion.recv_timeout(Duration::from_secs(3));
        // 先释放模拟阻塞再断言，避免回归失败时测试进程一直等待线程退出。
        let _=release.send(());thread.join().unwrap();
        exited.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(result.expect("runtime cleanup must be bounded").unwrap_err().to_string(),"completed business error");
    }
    // 对照上一例，这次让业务任务本身等待超过一秒。运行时的清理期限不能提前截断业务提交。
    #[test]fn background_shutdown_waits_for_business_completion_before_cleanup(){
        let (started,ready)=std::sync::mpsc::channel();
        let (release,pending)=tokio::sync::oneshot::channel();
        let (finished,completion)=std::sync::mpsc::channel();
        let committed=Arc::new(AtomicBool::new(false));let saved=committed.clone();
        let thread=std::thread::spawn(move||{
            let result=run_background(async move {
                let _=started.send(());
                pending.await.context("business completion channel closed")?;
                saved.store(true,Ordering::Relaxed);Ok(())
            });
            let _=finished.send(result);
        });
        let ready=ready.recv_timeout(Duration::from_secs(3));
        let early=completion.recv_timeout(Duration::from_millis(1200));
        let _=release.send(());
        let result=completion.recv_timeout(Duration::from_secs(3));thread.join().unwrap();
        ready.unwrap();
        assert!(matches!(early,Err(std::sync::mpsc::RecvTimeoutError::Timeout)),"business work must outlive the runtime cleanup timeout");
        result.unwrap().unwrap();assert!(committed.load(Ordering::Relaxed));
    }
    fn sample_row()->Record {Record{uid:1,room:2,kind:"anchor".into(),id:3,title:"test".into(),status:"joined".into(),detail:String::new(),end:100,updated:1,info:Default::default()}}
    #[test]
    fn notice_names_preserve_real_prefixes_and_fall_back_without_changing_logs() {
        let view=Shared::default();
        let detail="奖品 · 本人中奖：6 电池";
        assert_eq!(room_notice_message(&view,2,"",detail),"未知主播 · 奖品 · 本人中奖：6 电池");
        view.lock().unwrap().rooms.push(RoomSnapshot{source:2,id:2,name:" 星河 ".into(),..Default::default()});
        assert_eq!(room_notice_message(&view,2," ",detail),"星河 · 奖品 · 本人中奖：6 电池");
        for name in ["东爱璃Lovely","主播 星河","超级主播","主播  A"] {
            assert_eq!(room_notice_message(&view,2,name,detail),format!("{name} · {detail}"));
            assert_eq!(room_message(&view,2,name,detail),format!("主播 {name} · {detail}"));
        }
    }
    // 构造同房同号的天选和红包，再加一场不同编号的红包，检查通知跳转仍能唯一定位账本条目。
    #[test]
    fn discovery_notices_keep_full_record_identity_and_lottery_kind() {
        let cfg = runtime_config(Config { notify_discovery: true, ..Default::default() });
        let view = Shared::default();
        let anchor = Record { uid: 3, room: 42, kind: "anchor".into(), id: 77, status: "found".into(),
            info:crate::lottery_info::LotteryInfo{host:"主播 星河".into(),..Default::default()},..sample_row() };
        let mut red_info=crate::lottery_info::LotteryInfo::capture("red","",&json!({"rp_type":3}));
        red_info.host="主播 星河".into();
        let red = Record { kind: "red".into(), info:red_info, ..anchor.clone() };
        // 发现时没有 icon_url 就不编造默认奖图；有官方来源时仍须随正确的记录身份传递。
        let mut other_red = Record { id: 78, ..red.clone() };
        other_red.info = crate::lottery_info::LotteryInfo::capture("red", "主播 星河", &json!({
            "rp_type":3,"icon_url":"//i0.hdslb.com/bfs/live/red.png"
        }));
        for row in [&anchor, &red, &other_red] { notify_discovery(row, &cfg, &view); }
        let state = view.lock().unwrap();
        let anchor_key = crate::notification::RecordId::new(&anchor);
        let red_key = crate::notification::RecordId::new(&red);
        let other_key = crate::notification::RecordId::new(&other_red);
        assert!(!anchor_key.red && red_key.red && red_key != other_key && red_key.room == other_key.room);
        let expected = [
            crate::notification::Kind::Discovery(anchor_key),
            crate::notification::Kind::RedDiscovery(red_key),
            crate::notification::Kind::RedDiscovery(other_key),
        ];
        assert_eq!(state.notifications.len(), expected.len());
        for (notice, kind) in state.notifications.iter().zip(expected) {
            let label=if matches!(kind,crate::notification::Kind::Discovery(_)){"天选"}else{"红包"};
            assert_eq!(notice.title,"发现新抽奖");
            assert_eq!(notice.body,format!("主播 星河 · {label} · test"));
            assert_eq!(notice.kind, kind);
            assert_eq!(notice.image_url.as_deref(),(kind == crate::notification::Kind::RedDiscovery(other_key))
                .then_some("https://i0.hdslb.com/bfs/live/red.png"));
            assert_eq!(notice.kind.target(), crate::notification::Target::Record(match kind {
                crate::notification::Kind::Discovery(key) | crate::notification::Kind::RedDiscovery(key) => key,
                _ => unreachable!(),
            }));
        }
        assert!(state.logs.iter().any(|log|log.contains("发现抽奖 77 · 主播 主播 星河 · 天选 · test")));
    }
    #[test]
    fn join_notices_keep_receipt_details_and_targets_without_host_labels() {
        // 独立临时账本和本地 HTTP 回执，不读取真实账号，也不向系统派发通知。
        let dir=std::env::temp_dir().join(format!("bili-join-notice-{}-{}",std::process::id(),now()));
        std::fs::create_dir(&dir).unwrap();
        let mut ledger=Ledger::open(&dir).unwrap();
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for (index,truncated) in [false,true].into_iter().enumerate() {
            let id=100+index as u64;
            let packet=json!({"lot_id":id,"room_id":12,"end_time":now()+600,"join_requirement":0,"receive_type":0,"rp_type":0});
            let detail=packet.clone();
            let server=local_server_with_body(move |request,_| {
                if request.contains("RedPocketGetInfo") {return json!([detail]);}
                assert!(request.starts_with("POST ")&&request.contains("RedPocketDraw"),"{request}");json!({})
            },move |request|truncated&&request.starts_with("POST "));
            let cfg=runtime_config(Config{rooms:vec![12],auto_red:true,notify_discovery:false,notify_joined:true,notify_failed:true,..Default::default()});
            let mut room=configured_room(&cfg,12);room.anchor=77;room.name="主播 星河".into();
            let stop=Arc::new(AtomicBool::new(false));
            let api=Api::new("bili_jct=mock".into(),stop.clone()).unwrap().with_test_endpoint(server.endpoint.clone());
            let view=Shared::default();
            rt.block_on(handle_lottery(&api,&cfg,1,&room,"red",packet,&mut ledger,&view,&stop)).unwrap();
            let row=ledger.find(1,12,"red",id).unwrap();
            assert_eq!(row.status,if truncated {"uncertain"} else {"joined"});
            let state=view.lock().unwrap();
            assert_eq!(state.notifications.len(),1);
            let notice=&state.notifications[0];
            assert_eq!(notice.title,if truncated {"参与待确认"} else {"参与成功"});
            assert_eq!(notice.body,format!("主播 星河 · {} · {}",row.display_title(),row.detail));
            let key=crate::notification::RecordId::new(row);
            assert_eq!(notice.kind,if truncated {crate::notification::Kind::Failed(key)} else {crate::notification::Kind::Joined(key)});
            assert_eq!(notice.kind.target(),crate::notification::Target::Record(key));
            assert!(state.logs.iter().any(|log|log.contains(&format!("主播 主播 星河 · 抽奖 {id} · {}",notice.title))));
            assert_eq!(server.requests.lock().unwrap().iter().filter(|request|request.starts_with("POST ")).count(),1);
        }
        drop(ledger);std::fs::remove_dir_all(dir).unwrap();
    }
    fn configured_room(config:&RuntimeConfig,source:u64)->Room {let mut rooms=Vec::new();sync_rooms(&mut rooms,&config.lock().unwrap());rooms.into_iter().find(|room|room.source==source).unwrap()}
    struct LocalServer {endpoint:String,requests:Arc<Mutex<Vec<String>>>,stop:Arc<AtomicBool>,thread:Option<std::thread::JoinHandle<()>>}
    impl Drop for LocalServer {fn drop(&mut self){self.stop.store(true,Ordering::Relaxed);if let Some(thread)=self.thread.take(){let result=thread.join();if !std::thread::panicking(){result.unwrap();}}}}
    // 每条本地连接由独立线程处理。先记录请求再调用处理函数，便于用例在响应前修改配置或停止任务，
    // 同时让其他房间照常收发，避免模拟服务器自己造成串行阻塞。
    fn local_server(handler:impl Fn(&str,&AtomicBool)->Value+Send+Sync+'static)->LocalServer {
        local_server_with_body(handler, |_| false)
    }
    // 按请求选择是否只发半段正文，响应头仍声明完整长度，模拟服务端已收到写入但客户端拿不到完整回执。
    fn local_server_with_body(handler:impl Fn(&str,&AtomicBool)->Value+Send+Sync+'static,
        truncate:impl Fn(&str)->bool+Send+Sync+'static)->LocalServer {
        use std::io::{Read,Write};
        let truncate=Arc::new(truncate);
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();let endpoint=format!("http://{}",listener.local_addr().unwrap());
        let stop=Arc::new(AtomicBool::new(false));let flag=stop.clone();let requests=Arc::new(Mutex::new(Vec::new()));let received=requests.clone();let handler=Arc::new(handler);
        let thread=std::thread::spawn(move||{
            let mut clients=Vec::new();while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream,_))=>{let received=received.clone();let handler=handler.clone();let flag=flag.clone();let truncate=truncate.clone();clients.push(std::thread::spawn(move||{
                        stream.set_nonblocking(false).unwrap();stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();let mut input=Vec::new();let mut buffer=[0;4096];
                        let header_end=loop {if let Some(end)=input.windows(4).position(|part|part==b"\r\n\r\n"){break end+4;}let count=stream.read(&mut buffer).unwrap_or(0);if count==0||input.len()>65536{return;}input.extend_from_slice(&buffer[..count]);};
                        let headers=String::from_utf8_lossy(&input[..header_end]);let request=headers.lines().next().unwrap_or("").to_string();
                        let length=headers.lines().find_map(|line|{let (key,value)=line.split_once(':')?;key.eq_ignore_ascii_case("content-length").then(||value.trim().parse::<usize>().unwrap())}).unwrap_or(0);
                        while input.len()<header_end+length {let count=stream.read(&mut buffer).unwrap_or(0);if count==0||input.len()>65536{return;}input.extend_from_slice(&buffer[..count]);}
                        let form=String::from_utf8_lossy(&input[header_end..header_end+length]);
                        received.lock().unwrap().push(if form.is_empty(){request.clone()}else{format!("{request}\n{form}")});let data=handler(&request,&flag);let body=json!({"code":0,"data":data}).to_string();
                        let header=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
                        let length=if truncate(&request) {body.len()/2} else {body.len()};
                        let _=stream.write_all(header.as_bytes()).and_then(|_|stream.write_all(&body.as_bytes()[..length]));
                    }));},
                    Err(error) if error.kind()==std::io::ErrorKind::WouldBlock=>std::thread::sleep(Duration::from_millis(5)),
                    Err(error)=>panic!("mock accept failed: {error}"),
                }
            }
            for client in clients {client.join().unwrap();}
        });
        LocalServer{endpoint,requests,stop,thread:Some(thread)}
    }
    async fn locally_observed(check:impl Fn()->bool)->Result<()> {
        tokio::time::timeout(Duration::from_secs(3),async {while !check(){tokio::time::sleep(Duration::from_millis(10)).await;}}).await.context("local engine condition timed out")
    }
    #[test]fn batch_status_resolves_short_ids_and_rejects_missing_or_wrong_identity(){
        let room=Room::new(631);
        let value=json!({"by_room_ids":{"41682":{"room_id":41682,"short_id":631,"uid":1950658,"uname":"主播","live_status":1}}});
        let info=batch_room_info(&value,&room).unwrap();assert_eq!(info.id,41682);assert_eq!(info.name,"主播");
        assert!(batch_room_info(&value,&Room::new(99)).is_err());
        assert!(batch_room_info(&json!({"by_room_ids":{"631":{"room_id":999,"uid":1,"live_status":1}}}),&room).is_err());
        assert!(room_info(&json!({"room_id":1,"uid":1})).is_err());
    }
    #[test]fn reassigned_short_id_overrides_the_previous_canonical_room(){
        let mut short=Room::new(631);
        short.id=41682;
        let canonical=Room::new(41682);
        let mut batch=json!({"by_room_ids":{
            "41682":{"room_id":41682,"short_id":0,"uid":7,"live_status":1},
            "777":{"room_id":777,"short_id":"631","uid":8,"live_status":1}
        }});
        assert_eq!(batch_room_info(&batch,&short).unwrap().id,777);
        assert_eq!(batch_room_info(&batch,&canonical).unwrap().id,41682);
        batch["by_room_ids"].as_object_mut().unwrap().remove("777");
        for other in [0,999] {
            batch["by_room_ids"]["41682"]["short_id"]=json!(other);
            assert!(batch_room_info(&batch,&short).is_err());
            assert_eq!(batch_room_info(&batch,&canonical).unwrap().id,41682);
        }
        batch["by_room_ids"]["41682"].as_object_mut().unwrap().remove("short_id");
        assert_eq!(batch_room_info(&batch,&short).unwrap().id,41682);
    }
    #[test]fn cached_name_is_only_used_for_the_same_canonical_room_without_a_new_name(){
        for (id,name,expected) in [(41682," ","星河"),(41682,"新名","新名"),(777,"","")] {
            let mut room=Room::new(631);
            room.name="星河".into();
            let mut info=room_info(&json!({"room_id":id,"uid":9,"live_status":1,"uname":name})).unwrap();
            fill_saved_host(&mut info,Some((41682,"星河".into())));
            apply_room_info(&mut room,info,&Config::default(),100);
            assert_eq!(room.name,expected);
            assert_eq!(room.id,id);
        }
    }
    // 同一个规范房间仍保留两条配置来源。对照标题缺失与显式清空，检查重复发布是否改变视图版本。
    #[test]fn room_snapshots_keep_alias_name_and_title_separate(){
        let config=runtime_config(Config{rooms:vec![631,41682],..Default::default()});let mut rooms=Vec::new();sync_rooms(&mut rooms,&config.lock().unwrap());
        let view=Arc::new(Mutex::new(crate::model::View::default()));refresh_rooms(&view,&rooms);
        assert!(view.lock().unwrap().rooms.iter().all(|room|room.live.is_none()));
        let value=json!({"by_room_ids":{"41682":{"room_id":41682,"short_id":631,"uid":1950658,"uname":"主播  A","title":"直播标题 · B","live_status":"1"}}});
        for room in &mut rooms {let info=batch_room_info(&value,room).unwrap();apply_room_info(room,info,&config.lock().unwrap(),100);room.connected=true;}
        refresh_rooms(&view,&rooms);
        let expected=vec![RoomSnapshot{source:631,id:41682,anchor:1950658,name:"主播  A".into(),title:"直播标题 · B".into(),live_time:None,live:Some(1),connected:true},RoomSnapshot{source:41682,id:41682,anchor:1950658,name:"主播  A".into(),title:"直播标题 · B".into(),live_time:None,live:Some(1),connected:true}];
        assert_eq!(view.lock().unwrap().rooms,expected);let revision=view.lock().unwrap().revision;refresh_rooms(&view,&rooms);assert_eq!(view.lock().unwrap().revision,revision);
        apply_room_info(&mut rooms[0],room_info(&json!({"room_id":41682,"uid":1950658,"live_status":1})).unwrap(),&config.lock().unwrap(),101);
        assert_eq!(rooms[0].title,"直播标题 · B","room_init without metadata must not erase the batch title");
        apply_room_info(&mut rooms[0],room_info(&json!({"room_id":41682,"uid":1950658,"title":"","live_status":1})).unwrap(),&config.lock().unwrap(),102);assert!(rooms[0].title.is_empty());
    }
    #[test]fn dynamic_rooms_preserve_survivors_and_retire_readded_sources(){
        let config=runtime_config(Config{rooms:vec![631,41682],auto_anchor:true,auto_follow:true,..Default::default()});let mut rooms=Vec::new();sync_rooms(&mut rooms,&config.lock().unwrap());
        for room in &mut rooms {room.id=41682;room.checked=true;room.live=1;room.next=999;room.name="保留主播".into();room.title="保留标题".into();}
        let deleted=rooms[0].clone();let survivor=rooms[1].clone();
        let update=Config{rooms:vec![99,41682],auto_anchor:true,auto_follow:true,..Default::default()};publish_config(&config,update.clone()).unwrap();sync_rooms(&mut rooms,&config.lock().unwrap());
        assert_eq!(rooms.iter().map(|room|room.source).collect::<Vec<_>>(),vec![99,41682]);
        let kept=rooms.iter().find(|room|room.source==41682).unwrap();assert_eq!(kept.key(),survivor.key());assert_eq!(kept.title,"保留标题");assert_eq!(kept.next,999);
        assert_eq!(next_status(&rooms,&HashSet::new(),&HashSet::new(),100).unwrap().0,vec![99,41682]);
        let fresh=rooms.iter().find(|room|room.source==99).unwrap();assert!(!fresh.checked);assert_eq!(fresh.status_next,0);assert_eq!(fresh.next,0);
        assert!(write_guard(&config,&deleted,"anchor","奖品",now()+600,true,&json!({"require_type":0})).unwrap_err().to_string().contains("房间已移除"));
        assert!(write_guard(&config,kept,"anchor","奖品",now()+600,true,&json!({"require_type":0})).is_ok(),"a surviving canonical alias remains eligible");
        // 即便监控循环没观察到中间的删除状态，发布动作也必须使旧身份令牌失效。
        publish_config(&config,Config{rooms:vec![41682],..update.clone()}).unwrap();publish_config(&config,Config{rooms:vec![631,41682],..update}).unwrap();sync_rooms(&mut rooms,&config.lock().unwrap());
        let readded=rooms.iter().find(|room|room.source==631).unwrap();assert_ne!(readded.key(),deleted.key());assert!(!readded.checked);assert!(readded.name.is_empty());assert!(readded.title.is_empty());assert!(!room_current(&config.lock().unwrap(),&deleted));
        apply_room_info(&mut rooms[0],room_info(&json!({"room_id":41682,"uid":1950658,"live_status":1})).unwrap(),&config.lock().unwrap(),100);
        assert_eq!(next_poll(&rooms,&HashSet::new(),100,&config.lock().unwrap()),Some(0),"newly resolved live room must be polled immediately");
    }
    // 同版快照检查引用是否共享。删后重加再比较新旧快照，确认旧快照仍自洽且新版本能拒绝旧来源。
    #[test]fn monitor_snapshots_share_unchanged_config_and_preserve_generation_isolation(){
        let initial=Config{rooms:vec![12,99],..Default::default()};let config=runtime_config(initial.clone());
        let snapshot=config.lock().unwrap().clone();let again=config.lock().unwrap().clone();
        assert!(Arc::ptr_eq(&snapshot.config,&again.config));assert!(Arc::ptr_eq(&snapshot.room_generations,&again.room_generations));
        let old=configured_room(&config,12);let survivor=configured_room(&config,99);
        publish_config(&config,Config{rooms:vec![99],..initial.clone()}).unwrap();publish_config(&config,initial).unwrap();
        let current=config.lock().unwrap().clone();assert_ne!(current.revision,snapshot.revision);
        assert!(room_current(&snapshot,&old));assert!(!room_current(&current,&old));assert!(room_current(&current,&survivor));
        assert!(!Arc::ptr_eq(&snapshot.config,&current.config));assert!(!Arc::ptr_eq(&snapshot.room_generations,&current.room_generations));
    }
    // 用持续等待的任务代替真实连接，通过任务取消结果验证只有删除最后一个别名时才释放连接。
    #[test]fn removing_the_last_alias_aborts_its_socket(){
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();rt.block_on(async {
            let mut sockets=JoinSet::new();let handle=sockets.spawn(std::future::pending::<()>());let mut active=HashMap::from([(41682,(1,handle))]);
            let mut rooms=vec![Room::new(631),Room::new(41682)];for room in &mut rooms {room.id=41682;room.checked=true;room.live=1;room.connected=true;}
            rooms.remove(0);prune_sockets(&mut active,&mut rooms);assert!(socket_current(&active,41682,1),"the canonical socket is shared by remaining aliases");
            rooms.clear();prune_sockets(&mut active,&mut rooms);assert!(active.is_empty());
            let cancelled=tokio::time::timeout(Duration::from_secs(1),sockets.join_next()).await.unwrap().unwrap().unwrap_err();assert!(cancelled.is_cancelled());
        });
    }
    #[test]fn config_readd_prunes_old_socket_before_new_room_is_resolved(){
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();rt.block_on(async {
            let config=runtime_config(Config{rooms:vec![12],..Default::default()});
            let mut rooms=vec![configured_room(&config,12)];rooms[0].checked=true;rooms[0].live=1;
            let mut sockets=JoinSet::new();let handle=sockets.spawn(std::future::pending::<()>());
            let mut active=HashMap::from([(12,(1,handle))]);let mut fallback=HashSet::from([12]);
            publish_config(&config,Config::default()).unwrap();publish_config(&config,Config{rooms:vec![12],..Default::default()}).unwrap();
            sync_room_config(&mut rooms,&config.lock().unwrap(),&mut fallback,&mut active);assert_eq!(rooms.len(),1);assert!(!rooms[0].checked);
            assert!(!socket_current(&active,12,1));assert!(fallback.is_empty());
            let cancelled=tokio::time::timeout(Duration::from_secs(1),sockets.join_next()).await.unwrap().unwrap().unwrap_err();assert!(cancelled.is_cancelled());
        });
    }
    // 删除编号较小的房间并同时缩减连接数。若先按编号裁剪连接，会误关仍需保留的房间。
    #[test]fn removed_sockets_do_not_displace_survivors_when_connection_limit_shrinks(){
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();rt.block_on(async {
            let config=runtime_config(Config{rooms:vec![1,2],websocket_limit:2,..Default::default()});let mut rooms=Vec::new();sync_rooms(&mut rooms,&config.lock().unwrap());
            for room in &mut rooms {room.checked=true;room.live=1;room.connected=true;}
            let mut sockets=JoinSet::new();let mut active=HashMap::new();
            for id in [1,2] {active.insert(id,(id,sockets.spawn(std::future::pending::<()>())));}
            let mut fallback=HashSet::from([1,2]);publish_config(&config,Config{rooms:vec![2],websocket_limit:1,..Default::default()}).unwrap();let cfg=config.lock().unwrap().clone();
            sync_room_config(&mut rooms,&cfg,&mut fallback,&mut active);
            assert_eq!(active.keys().copied().collect::<Vec<_>>(),vec![2]);assert_eq!(fallback,HashSet::from([2]));assert!(rooms[0].connected);assert!(active.len()<=cfg.websocket_limit);
            sockets.abort_all();while sockets.join_next().await.is_some(){}
        });
    }
    // 容量设为一，让第二条消息停在预留容量的步骤。此时删除再重加房间，释放容量后应丢弃旧消息。
    #[test]fn deleted_and_readded_room_cannot_fill_a_waiting_work_queue(){
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();rt.block_on(async {
            let config=runtime_config(Config{rooms:vec![12],..Default::default()});let room=configured_room(&config,12);let current=config.clone();let (tx,mut rx)=mpsc::channel(1);
            let sender=tokio::spawn(async move {queue_lotteries(&room,"red",vec![json!({"lot_id":1}),json!({"lot_id":2})],&tx,&current).await});
            tokio::time::sleep(Duration::from_millis(20)).await;assert!(!sender.is_finished());
            publish_config(&config,Config::default()).unwrap();publish_config(&config,Config{rooms:vec![12],..Default::default()}).unwrap();
            assert!(matches!(rx.recv().await,Some(Work::Lottery{..})));assert!(tokio::time::timeout(Duration::from_secs(1),rx.recv()).await.unwrap().is_none());sender.await.unwrap().unwrap();
        });
    }
    #[test]fn deleted_room_rejects_queued_work_and_all_unsent_writes(){
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();rt.block_on(async {
            let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();let endpoint=format!("http://{}",listener.local_addr().unwrap());
            let config=runtime_config(Config{rooms:vec![631,41682],auto_anchor:true,auto_red:true,auto_follow:true,..Default::default()});let mut room=configured_room(&config,631);room.id=41682;room.anchor=1950658;
            let stop=Arc::new(AtomicBool::new(false));let api=Api::new("bili_jct=mock".into(),stop.clone()).unwrap().with_test_endpoint(endpoint);let end=now()+600;
            let follow=guarded_api(&api,&config,&room,"anchor","奖品",end,true,&json!({"require_type":1}));
            let started=Arc::new(AtomicBool::new(false));let join=guarded_api(&api,&config,&room,"red","人气红包",end,false,&json!({"join_requirement":0})).with_write_started(started.clone());
            publish_config(&config,Config{rooms:vec![41682],auto_anchor:true,auto_red:true,auto_follow:true,..Default::default()}).unwrap();
            for (base,path) in [(MAIN,"/x/relation/modify"),(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/FollowSender")] {
                assert_eq!(follow.post(base,path,&[]).await.unwrap_err().to_string(),"房间已移除，取消未发送请求");
            }
            publish_config(&config,Config{rooms:vec![631,41682],auto_anchor:true,auto_red:true,auto_follow:true,..Default::default()}).unwrap();
            assert_eq!(join.join_red(1,room.anchor,room.id,3).await.unwrap_err().to_string(),"房间已移除，取消未发送请求");assert!(!started.load(Ordering::Relaxed));
            assert_eq!(follow.post(LIVE,"/xlive/lottery-interface/v1/Anchor/Join",&[]).await.unwrap_err().to_string(),"房间已移除，取消未发送请求");
            let view=Arc::new(Mutex::new(crate::model::View::default()));let mut ledger=Ledger::default();ledger.rows=vec![Record{room:41682,..sample_row()}];let before=ledger.rows.clone();
            // 故意使用冲突 ID，证明旧任务在解析、详情读取、发现日志和账本写入之前就退出。
            for kind in ["anchor","red"] {handle_lottery(&api,&config,1,&room,kind,json!({"id":3,"lot_id":4}),&mut ledger,&view,&stop).await.unwrap();}
            assert_eq!(ledger.rows,before);assert!(view.lock().unwrap().logs.is_empty());assert!(matches!(listener.accept(),Err(error) if error.kind()==std::io::ErrorKind::WouldBlock));
        });
    }
    // 先确认整个冷却阶段没有请求，再清除冷却并观察状态、两类轮询和弹幕节点查询是否都恢复。
    // 模拟服务返回空节点列表，测试止于连接准备阶段。
    #[tokio::test]
    async fn room_reads_and_connections_resume_after_shared_cooldown() -> Result<()> {
        let server=local_server(|request,_| {
            assert!(request.starts_with("GET "));
            if request.contains("getRoomBaseInfo") {
                json!({"by_room_ids":{"12":{"room_id":12,"uid":112,"live_status":1}}})
            } else if request.contains("RedPocketActiveList") {json!({"list":[]})}
            else if request.contains("/nav") {json!({"wbi_img":{"img_url":"https://i0.hdslb.com/7cd084941338484aae1ad9425b84077c.png","sub_url":"https://i0.hdslb.com/4932caff0ff746eab6f01bf08b70ac45.png"}})}
            else if request.contains("getDanmuInfo") {json!({"host_list":[]})}
            else {assert!(request.contains("Anchor/Check"));json!({})}
        });
        let stop=Arc::new(AtomicBool::new(false));
        let api=Api::new(String::new(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
        api.set_test_cooldown_until(now()+300);
        let cfg=runtime_config(Config{rooms:vec![12],websocket_limit:1,result_check_enabled:false,..Default::default()});
        let view=Shared::default();
        let (work,_rx)=mpsc::channel(4);
        let (results,_results)=mpsc::channel(4);
        let monitor=monitor_rooms(&cfg,&api,1,&stop,&view,work,results);
        tokio::pin!(monitor);
        assert!(tokio::time::timeout(Duration::from_millis(250),&mut monitor).await.is_err());
        assert!(server.requests.lock().unwrap().is_empty());
        api.set_test_cooldown_until(0);
        tokio::select! {
            result=&mut monitor=>panic!("monitor exited early: {result:?}"),
            observed=locally_observed(|| {
                let requests=server.requests.lock().unwrap();
                ["getRoomBaseInfo","Anchor/Check","RedPocketActiveList","getDanmuInfo"].iter().all(|path|requests.iter().any(|r|r.contains(path)))
            })=>observed?,
        }
        assert_eq!(api.cooldown_seconds(),0);
        let medal = api.for_medals(Default::default())?;
        let read = medal.recent_room(112, 12).expect("监控已确认的状态应供同账号勋章墙复用");
        assert_eq!((read.room, read.anchor, read.live), (12, 112, 1));
        stop.store(true,Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(1),monitor).await??;
        Ok(())
    }
    #[tokio::test]
    async fn cooldown_defers_room_queries_without_warning_fanout() -> Result<()> {
        let server=local_server(|request,_| {
            assert!(request.starts_with("GET "));
            if request.contains("getRoomBaseInfo") {
                json!({"by_room_ids":{"12":{"room_id":12,"uid":112,"live_status":1}}})
            } else if request.contains("RedPocketActiveList") {json!({"list":[]})}
            else {assert!(request.contains("Anchor/Check"));json!({})}
        });
        let stop=Arc::new(AtomicBool::new(false));
        let api=Api::new(String::new(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
        let cfg=runtime_config(Config{rooms:vec![12],websocket_limit:0,result_check_enabled:false,..Default::default()});
        let view=Arc::new(Mutex::new(crate::model::View::default()));
        let (work,_rx)=mpsc::channel(4);
        let (results,_results)=mpsc::channel(4);
        api.set_test_cooldown_until(now()+300);
        let mut room=configured_room(&cfg,12);
        room.live=1;room.next=0;room.red_next=0;
        let blocked=poll_room(&api,&room,&work,&cfg).await;
        assert!(blocked.anchor.is_none()&&blocked.red.is_none());
        let monitor=monitor_rooms(&cfg,&api,1,&stop,&view,work,results);
        tokio::pin!(monitor);
        assert!(tokio::time::timeout(Duration::from_millis(350),&mut monitor).await.is_err());
        assert!(server.requests.lock().unwrap().is_empty());
        assert!(!view.lock().unwrap().logs.iter().any(|e|e.contains("风控冷却")));
        api.set_test_cooldown_until(0);
        tokio::select! {
            result=&mut monitor=>panic!("monitor exited early: {result:?}"),
            observed=locally_observed(||server.requests.lock().unwrap().iter().any(|r|r.contains("RedPocketActiveList")))=>observed?,
        }
        stop.store(true,Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(1),monitor).await??;
        assert_eq!(server.requests.lock().unwrap().len(),3);
        Ok(())
    }
    // 分别挂起首批房间状态和一个房间的活动查询，再交错发布删除、新增、重加配置。
    // 旧响应不能覆盖新标题或产生新的发现，已移除房间的账本记录仍应收到补查结果。
    #[test]fn monitor_hot_add_remove_rejects_stale_reads_and_keeps_result_checks(){
        let release_status=Arc::new(AtomicBool::new(false));let status_flag=release_status.clone();let release_poll=Arc::new(AtomicBool::new(false));let poll_flag=release_poll.clone();
        let first_status=Arc::new(AtomicBool::new(true));let first=first_status.clone();
        let server=local_server(move |request,stop|{
            assert!(request.starts_with("GET "),"monitor test must never write: {request}");
            let target=request.split_whitespace().nth(1).unwrap();let query=target.split_once('?').map(|(_,query)|query).unwrap_or("");let params=url::form_urlencoded::parse(query.as_bytes()).into_owned().collect::<Vec<_>>();
            if request.contains("getRoomBaseInfo") {
                let initial=first.swap(false,Ordering::Relaxed);if initial {while !status_flag.load(Ordering::Relaxed)&&!stop.load(Ordering::Relaxed){std::thread::sleep(Duration::from_millis(5));}}
                let rows=params.iter().filter(|(key,_)|key=="room_ids").map(|(_,id)|{let id=id.parse::<u64>().unwrap();(id.to_string(),json!({"room_id":id,"uid":id+100,"uname":format!("主播{id}"),"title":if initial{format!("旧标题{id}")}else{format!("新标题{id}")},"live_status":if id==77{0}else{1}}))}).collect::<serde_json::Map<_,_>>();json!({"by_room_ids":rows})
            }else if request.contains("Anchor/Check") {
                let room=params.iter().find(|(key,_)|key=="roomid").unwrap().1.parse::<u64>().unwrap();
                if room==33 {while !poll_flag.load(Ordering::Relaxed)&&!stop.load(Ordering::Relaxed){std::thread::sleep(Duration::from_millis(5));}}
                if [33,44].contains(&room){json!({"id":room*100+9,"award_name":"本地奖品","end_time":now()+600})}else{json!({})}
            }else if request.contains("RedPocketActiveList"){json!({"list":[]})}
            else if request.contains("RedPocketGetWinners"){json!({"lot_id":3,"winner_list":[{"uid":1}]})}
            else{panic!("unexpected local request: {request}");}
        });
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();let outcome=rt.block_on(async {
            let stop=Arc::new(AtomicBool::new(false));let api=Api::new(String::new(),stop.clone())?.with_test_endpoint(server.endpoint.clone());let initial=Config{rooms:vec![12,77],websocket_limit:0,result_check_enabled:false,..Default::default()};let config=runtime_config(initial.clone());
            let view=Arc::new(Mutex::new(crate::model::View{records:vec![Record{room:33,kind:"red".into(),end:now()-1,..sample_row()}],..Default::default()}));let (tx,mut work)=mpsc::channel(64);let (result_tx,mut results)=mpsc::channel(64);
            let monitor=monitor_rooms(&config,&api,1,&stop,&view,tx,result_tx);tokio::pin!(monitor);
            tokio::select! {result=&mut monitor=>anyhow::bail!("monitor exited before initial status: {result:?}"),result=locally_observed(||server.requests.lock().unwrap().iter().any(|request|request.contains("getRoomBaseInfo")))=>result?}
            publish_config(&config,Config{rooms:vec![33,77],..initial.clone()})?;
            tokio::select! {result=&mut monitor=>anyhow::bail!("monitor exited during add: {result:?}"),result=locally_observed(||server.requests.lock().unwrap().iter().any(|request|request.contains("Anchor/Check")&&request.contains("roomid=33&_=")))=>result.context("new room waited behind stale batch")?}
            publish_config(&config,Config{rooms:vec![12,33,77],..initial.clone()})?;
            tokio::select! {result=&mut monitor=>anyhow::bail!("monitor exited during readd: {result:?}"),result=locally_observed(||view.lock().unwrap().rooms.iter().any(|room|room.source==12&&room.title=="新标题12"))=>result?}
            release_status.store(true,Ordering::Relaxed);
            tokio::select! {result=&mut monitor=>anyhow::bail!("monitor exited on old status response: {result:?}"),result=locally_observed(||view.lock().unwrap().rooms.iter().any(|room|room.source==77&&room.live==Some(0)))=>result?}
            ensure!(view.lock().unwrap().rooms.iter().any(|room|room.source==12&&room.title=="新标题12"),"old room generation overwrote readded room metadata");
            publish_config(&config,Config{rooms:vec![12,44],result_check_enabled:true,..initial})?;release_poll.store(true,Ordering::Relaxed);
            tokio::select! {result=&mut monitor=>anyhow::bail!("monitor exited while removing busy room: {result:?}"),result=locally_observed(||view.lock().unwrap().rooms.iter().any(|room|room.source==44&&room.live==Some(1))&&server.requests.lock().unwrap().iter().any(|request|request.contains("RedPocketActiveList")&&request.contains("room_id=44 ")))=>result?}
            let result=tokio::time::timeout(Duration::from_secs(3),async {
                tokio::select! {result=&mut monitor=>anyhow::bail!("monitor exited before removed-room result: {result:?}"),result=results.recv()=>Ok(result)}
            }).await.context("removed room lost result recovery")??;
            ensure!(matches!(result,Some(Work::Result{room:33,kind,..}) if kind=="red"),"removed room result was not preserved");
            stop.store(true,Ordering::Relaxed);tokio::time::timeout(Duration::from_secs(1),&mut monitor).await.context("monitor shutdown timed out")??;
            let snapshots=view.lock().unwrap().rooms.clone();ensure!(snapshots.iter().map(|room|room.source).collect::<Vec<_>>()==vec![12,44],"runtime room set was not replaced");
            let mut found=Vec::new();while let Ok(event)=work.try_recv(){if let Work::Lottery{room,value,..}=event {found.push((room.source,num(&value["id"])));}}
            ensure!(found==vec![(44,4409)],"deleted room's late discovery escaped generation checks: {found:?}");Ok::<_,anyhow::Error>(())
        });
        outcome.with_context(||format!("local requests={:?}",server.requests.lock().unwrap())).unwrap();
    }
    // 等回环服务确认收到了参与请求再移除房间，验证回执仍能把该次提交判为已参与。
    #[test]fn deleting_a_room_preserves_an_already_sent_participation_response(){
        let release=Arc::new(AtomicBool::new(false));let release_server=release.clone();let server=local_server(move |request,stop|{
            assert!(request.starts_with("POST ")&&request.contains("RedPocketDraw"));while !release_server.load(Ordering::Relaxed)&&!stop.load(Ordering::Relaxed){std::thread::sleep(Duration::from_millis(5));}json!({"accepted":true})
        });
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();let outcome=rt.block_on(async {
            let config=runtime_config(Config{rooms:vec![12],auto_red:true,..Default::default()});let room=configured_room(&config,12);let started=Arc::new(AtomicBool::new(false));let api=Api::new("bili_jct=mock".into(),Arc::new(AtomicBool::new(false)))?.with_test_endpoint(server.endpoint.clone());
            let api=guarded_api(&api,&config,&room,"red","人气红包",now()+600,false,&json!({"join_requirement":0})).with_write_started(started.clone());let request=api.join_red(1,2,12,3);tokio::pin!(request);
            tokio::select! {result=&mut request=>anyhow::bail!("POST completed before response release: {result:?}"),result=locally_observed(||!server.requests.lock().unwrap().is_empty())=>result?}
            ensure!(started.load(Ordering::Relaxed),"local POST was not marked sent");publish_config(&config,Config::default())?;
            ensure!(tokio::time::timeout(Duration::from_millis(100),&mut request).await.is_err(),"removing the room discarded the pending POST");release.store(true,Ordering::Relaxed);
            let response=tokio::time::timeout(Duration::from_secs(1),&mut request).await.context("local POST response timed out")?;let mut row=sample_row();finish_join(&mut row,response,started.load(Ordering::Relaxed));ensure!(row.status=="joined","sent POST acceptance was lost");Ok::<_,anyhow::Error>(())
        });outcome.unwrap();
    }
    #[test]
    fn viewer_fans_preserves_unknown_and_respects_explicit_detail() {
        for flag in [json!(true),json!(1),json!("1"),json!(" TRUE ")] {
            assert_eq!(viewer_fans(&json!({"is_fansclub":flag}),Some(false)),Some(true));
        }
        for flag in [json!(false),json!(0),json!("0"),json!(" False ")] {
            assert_eq!(viewer_fans(&json!({"is_fansclub":flag}),Some(true)),Some(false));
        }
        for flag in [json!(2),json!("unknown"),json!({})] {
            assert_eq!(viewer_fans(&json!({"is_fansclub":flag}),Some(true)),None);
        }
        for response in [json!({}),json!({"is_fansclub":null}),json!([{"is_fansclub":true}])] {
            for fallback in [None,Some(true),Some(false)] {
                assert_eq!(viewer_fans(&response,fallback),fallback);
            }
        }
    }
    #[test]
    fn red_fans_list_detail_and_ended_replay() {
        // 子进程独占临时账本，所有 HTTP 请求都发向本地模拟服务。
        const CHILD:&str="BILI_RED_FANS_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir=std::env::temp_dir().join(format!("bili-red-fans-{}-{}",std::process::id(),now()));
            std::fs::create_dir(&dir).unwrap();
            let result=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","engine::tests::red_fans_list_detail_and_ended_replay"])
                .env(CHILD,&dir).env("LOCALAPPDATA",&dir).output().unwrap();
            assert!(result.status.success(),"{} {}",String::from_utf8_lossy(&result.stdout),String::from_utf8_lossy(&result.stderr));
            assert!(dir.join("BiliLotteryRust/data.db").is_file());
            std::fs::remove_dir_all(dir).unwrap();
            return;
        }
        let dir=std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        assert_eq!(crate::store::dir(),dir.join("BiliLotteryRust"));
        assert!(dir.starts_with(std::env::temp_dir())&&!crate::store::dir().exists());
        let end=now()+600;
        // 31 沿用列表资格，32 被详情否决，33 另有付费条件，34 缺少资格证据。
        // 35 至 37 分别在不同层次放入冲突的房间号，均不应留下账本记录。
        let packet=move |id| json!({"lot_id":id,"room_id":12,"end_time":end,"join_requirement":2,"receive_type":0,"rp_type":0});
        let server=local_server(move |request,_| {
            if request.contains("Anchor/Check") {return json!({});}
            if request.contains("RedPocketActiveList") {
                return json!({"is_fansclub":" TRUE ","list":[packet(31),packet(32),packet(33),packet(32)]});
            }
            if request.contains("RedPocketGetInfo") {
                if request.contains("lot_id=31") {return json!({"lot_info":[packet(99),packet(31)]});}
                if request.contains("lot_id=32") {return json!({"is_fansclub":false,"list":[packet(32)]});}
                if request.contains("lot_id=33") {
                    let mut paid=packet(33);paid["need_pay"]=json!(true);return json!([paid]);
                }
                if request.contains("lot_id=34") {return json!([packet(34)]);}
                if request.contains("lot_id=35") {return json!({"room_id":13,"list":[packet(35)]});}
                if request.contains("lot_id=36") {
                    let mut wrong=packet(36);wrong["roomId"]=json!(13);return json!([wrong]);
                }
            }
            assert!(request.starts_with("POST ")&&request.contains("RedPocketDraw"),"{request}");
            json!({})
        });
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let cfg=runtime_config(Config{rooms:vec![12],auto_red:true,..Default::default()});
            let mut room=configured_room(&cfg,12);room.anchor=77;room.live=1;room.red_next=0;
            let stop=Arc::new(AtomicBool::new(false));
            let api=Api::new("bili_jct=mock".into(),stop.clone()).unwrap().with_test_endpoint(server.endpoint.clone());
            let view=Arc::new(Mutex::new(crate::model::View::default()));
            let mut ledger=Ledger::load().unwrap();ledger.attach_view(view.clone());
            let (tx,mut rx)=mpsc::channel(4);
            let outcome=poll_room(&api,&room,&tx,&cfg).await;
            assert!(matches!(outcome.red,Some(Ok(true))));
            assert!(outcome.anchor.is_none_or(|result|result.is_ok()));
            drop(tx);
            while let Some(Work::Lottery{room,kind,value})=rx.recv().await {
                handle_lottery(&api,&cfg,1,&room,kind,value,&mut ledger,&view,&stop).await.unwrap();
            }
            handle_lottery(&api,&cfg,1,&room,"red",packet(34),&mut ledger,&view,&stop).await.unwrap();
            for id in [35,36,37] {
                let mut wrong=packet(id);wrong["_fans"]=json!(true);
                if id==37 {wrong["room_id"]=json!(13);}
                let error=handle_lottery(&api,&cfg,1,&room,"red",wrong,&mut ledger,&view,&stop).await.unwrap_err();
                assert!(error.to_string().contains("房间不匹配"));
                assert!(ledger.find(1,12,"red",id).is_none());
            }
            for (id,status,qualification,reason) in [
                (31,"joined","已满足","接口已接受参与"),
                (32,"skipped","未满足","未满足粉丝团资格"),
                (33,"skipped","已满足","购买"),
                (34,"skipped","未确认","资格未确认"),
            ] {
                let before=ledger.find(1,12,"red",id).unwrap().clone();
                assert_eq!(before.status,status);
                assert!(before.info.requirement.contains(qualification),"{before:?}");
                assert!(before.detail.contains(reason),"{before:?}");
                let mut ended=packet(id);ended["lot_status"]=json!(2);ended["_fans"]=json!(true);
                for _ in 0..2 {
                    handle_lottery(&api,&cfg,1,&room,"red",ended.clone(),&mut ledger,&view,&stop).await.unwrap();
                }
                let after=ledger.find(1,12,"red",id).unwrap();
                assert_eq!(after.status,if id==31 {"joined"} else {"ended"});
                assert_eq!(after.info.requirement,before.info.requirement);
                assert_eq!(after.detail,before.detail);
            }
            assert_eq!(Ledger::load().unwrap().rows,view.lock().unwrap().records);
            let requests=server.requests.lock().unwrap();
            assert_eq!(requests.iter().filter(|s|s.starts_with("POST ")).count(),1);
            assert_eq!(requests.iter().filter(|s|s.contains("RedPocketGetInfo")).count(),6);
        });
    }
    #[test]fn deleting_and_readding_during_red_detail_read_discards_old_discovery(){
        let release=Arc::new(AtomicBool::new(false));let release_server=release.clone();let server=local_server(move |request,stop|{
            assert!(request.starts_with("GET ")&&request.contains("RedPocketGetInfo"));while !release_server.load(Ordering::Relaxed)&&!stop.load(Ordering::Relaxed){std::thread::sleep(Duration::from_millis(5));}json!({"list":[{"lot_id":3,"room_id":12,"end_time":now()+600}]})
        });
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();let outcome=rt.block_on(async {
            let initial=Config{rooms:vec![12],auto_red:true,..Default::default()};let config=runtime_config(initial.clone());let room=configured_room(&config,12);let stop=Arc::new(AtomicBool::new(false));let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
            let view=Arc::new(Mutex::new(crate::model::View::default()));let mut ledger=Ledger::default();
            {let processing=handle_lottery(&api,&config,1,&room,"red",json!({"lot_id":3}),&mut ledger,&view,&stop);tokio::pin!(processing);
                tokio::select! {result=&mut processing=>anyhow::bail!("detail completed before response release: {result:?}"),result=locally_observed(||!server.requests.lock().unwrap().is_empty())=>result?}
                publish_config(&config,Config::default())?;publish_config(&config,initial)?;release.store(true,Ordering::Relaxed);tokio::time::timeout(Duration::from_secs(1),&mut processing).await.context("local detail response timed out")??;
            }
            ensure!(ledger.rows.is_empty()&&view.lock().unwrap().logs.is_empty(),"stale detail response created a discovery or record");ensure!(server.requests.lock().unwrap().len()==1,"stale detail caused a follow or join request");Ok::<_,anyhow::Error>(())
        });outcome.unwrap();
    }
    #[test]fn batch_refresh_wakes_new_live_rooms_without_resetting_existing_poll_due(){
        let cfg=RuntimeState::new(Config::default());let mut room=Room::new(10);
        apply_room_info(&mut room,room_info(&json!({"room_id":10,"uid":2,"live_status":0,"uname":"主播"})).unwrap(),&cfg,100);
        assert!(room.checked);assert_eq!(room.status_next,340);assert!(next_poll(&[room.clone()],&HashSet::new(),100,&cfg).is_none());
        room.next=999;
        apply_room_info(&mut room,room_info(&json!({"room_id":10,"uid":2,"live_status":1})).unwrap(),&cfg,200);
        assert_eq!(room.next,0);assert_eq!(room.status_next,260);assert_eq!(room.name,"主播");
        room.next=500;
        apply_room_info(&mut room,room_info(&json!({"room_id":10,"uid":2,"live_status":1})).unwrap(),&cfg,250);
        assert_eq!(room.next,500);
    }
    #[test]fn poll_scheduler_prioritizes_socket_hints_and_skips_busy_or_offline_rooms(){
        let cfg=RuntimeState::new(Config::default());
        let mut rooms:Vec<_>=(1..=47).map(Room::new).collect();
        for room in &mut rooms {room.checked=true;room.live=if room.source>=45{1}else{0};}
        assert_eq!(next_poll(&rooms,&HashSet::new(),100,&cfg),Some(44));
        rooms[46].hint(false,100);assert_eq!(next_poll(&rooms,&HashSet::new(),100,&cfg),Some(46));
        let busy=HashSet::from([47,45]);assert_eq!(next_poll(&rooms,&busy,100,&cfg),Some(45));
        rooms[45].next=101;assert!(next_poll(&rooms,&busy,100,&cfg).is_none());
        rooms[45].next=100;assert_eq!(next_poll(&rooms,&busy,100,&cfg),Some(45));
    }
    // 列表中同一编号的更新要按顺序保留，详情中出现两条同号候选则无法确定应采信哪一条。
    #[test]fn red_list_dedup_preserves_updates_and_rejects_ambiguous_details(){
        let original=json!({"lot_id":7,"room_id":12});
        let other=json!({"lot_id":8});
        let ended=json!({"lot_id":7,"room_id":12,"lot_status":2,"winner_list":[{"uid":4}]});
        let mut rows=vec![original.clone(),other.clone(),original.clone(),ended.clone(),ended.clone()];
        dedup_red_rows(&mut rows,12);
        assert_eq!(rows,vec![original.clone(),other,ended.clone()]);
        assert!(red_detail(json!({"list":[original,ended]}),7,None).is_err());
        assert!(red_rows(json!({"list":null})).unwrap().is_empty());
        assert!(red_rows(json!({"lot_info":"unexpected"})).is_err());
    }
    #[test]fn one_socket_hint_is_consumed_for_all_room_aliases(){
        let cfg=RuntimeState::new(Config::default());
        let mut rooms=vec![Room::new(631),Room::new(41682)];
        for room in &mut rooms {room.id=41682;room.checked=true;room.live=1;room.hint(false,100);}
        let index=next_poll(&rooms,&HashSet::new(),100,&cfg).unwrap();let id=rooms[index].id;
        poll_started(&mut rooms,id);
        assert!(next_poll(&rooms,&HashSet::from([id]),100,&cfg).is_none());
        // 完成时推进所有别名；若准入后又到达新提示，则保留新一轮紧急轮询。
        for room in rooms.iter_mut().filter(|r|r.id==id&&!r.urgent()) {room.next=160;}
        assert!(next_poll(&rooms,&HashSet::new(),100,&cfg).is_none(),"one hint must not create a second poll through another alias");
        for room in &mut rooms {room.hint(false,100);}
        assert!(next_poll(&rooms,&HashSet::new(),100,&cfg).is_some(),"a subsequent hint must still wake the room");
    }
    #[test]fn hints_during_poll_do_not_cancel_the_other_kinds_backoff(){
        let cfg=Config{poll_seconds:10,red_poll_seconds:12,..Default::default()};
        let mut room=Room::new(7);room.checked=true;room.live=1;room.red_next=0;
        let outcome=PollOutcome{anchor:Some(Err(anyhow::anyhow!("busy"))),red:Some(Ok(false))};
        room.hint(true,99);
        outcome.schedule(&mut room,&cfg,100);
        assert_eq!((room.next,room.red_next),(130,0));
        poll_started(std::slice::from_mut(&mut room),7);
        room.hint(false,101);
        outcome.schedule(&mut room,&cfg,101);
        assert_eq!((room.next,room.red_next),(0,113));
        room.hint(true,102);
        outcome.schedule(&mut room,&cfg,102);
        assert_eq!((room.next,room.red_next),(0,0));
        poll_started(std::slice::from_mut(&mut room),7);
        outcome.schedule(&mut room,&cfg,103);
        assert_eq!((room.next,room.red_next),(133,115));
        assert!(!room.urgent());
    }
    // 101 间超过两个整批。即使第一批已再次到期，尚未查询的第 101 间仍应排在第三批首位。
    #[test]fn slow_status_batches_finish_initial_scan_before_refreshing_earlier_rooms(){
        let cfg=Config{poll_seconds:10,..Default::default()};let mut rooms:Vec<_>=(1..=101).map(Room::new).collect();
        let mut time=0;
        for expected_first in [1,51,101] {
            let (sources,batch)=next_status(&rooms,&HashSet::new(),&HashSet::new(),time).unwrap();
            assert!(batch);assert_eq!(sources.first().copied(),Some(expected_first));assert!(sources.len()<=ROOM_BATCH_SIZE);
            time+=12; // 每次成功响应都比已开播房间的状态检查周期更慢。
            for room in rooms.iter_mut().filter(|r|sources.contains(&r.source)) {
                let id=room.source;apply_room_info(room,RoomInfo{id,anchor:id+100,name:String::new(),title:None,live_time:None,live:1},&cfg,time);
            }
        }
        assert!(rooms.iter().all(|r|r.checked));
        assert_eq!(next_status(&rooms,&HashSet::new(),&HashSet::new(),time).unwrap().0.first().copied(),Some(50));
    }
    #[test]fn overdue_single_room_fallback_is_not_starved_by_normal_batches(){
        let mut rooms:Vec<_>=(1..=101).map(Room::new).collect();
        for room in &mut rooms {room.status_next=10;}
        rooms[100].status_next=0;let fallback=HashSet::from([101]);
        assert_eq!(next_status(&rooms,&HashSet::new(),&fallback,24),Some((vec![101],false)));
        rooms[100].status_next=40;
        assert_eq!(next_status(&rooms,&HashSet::new(),&fallback,24).unwrap(),((1..=50).collect::<Vec<_>>(),true));
        let busy=(1..=50).collect::<HashSet<_>>();
        assert_eq!(next_status(&rooms,&busy,&fallback,24).unwrap().0,(51..=100).collect::<Vec<_>>());
    }
    #[test]fn queued_relative_times_are_frozen_at_discovery(){
        let mut relative=json!({"id":3,"current_time":100,"end_time":160,"start_time":90});
        freeze_lottery_time(&mut relative,1000);let frozen=num(&relative["end_time"]);
        assert_eq!(frozen,1060);assert!(relative.get("current_time").is_none());
        assert_eq!(policy::end_at(&relative),frozen);
        assert!(relative.get("start_time").is_none());
        let saved=crate::lottery_info::LotteryInfo::capture("red","",&relative);
        assert_eq!(saved.red_start_at,Some(90));
        let mut unknown=json!({"last_time":60});freeze_lottery_time(&mut unknown,1000);assert_eq!(policy::end_at(&unknown),0);
        let mut sparse=crate::lottery_info::LotteryInfo::capture("red","",&unknown);
        assert_eq!(sparse.red_start_at,None);
        sparse.fill_missing(&saved);
        assert_eq!(sparse.red_start_at,Some(90));
    }
    #[test]fn full_work_queue_does_not_extend_later_lottery_deadlines(){
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        rt.block_on(async {
            let (tx,mut rx)=mpsc::channel(1);let config=runtime_config(Config{rooms:vec![12],..Default::default()});let room=configured_room(&config,12);
            let values=(1..=4).map(|id|json!({"lot_id":id,"current_time":100,"end_time":160})).collect();
            let sender=tokio::spawn(async move {queue_lotteries(&room,"red",values,&tx,&config).await});
            let first=rx.recv().await.unwrap();
            // 第二条填满队列，第三条等待容量，此时第四条也尚未进入队列。
            tokio::time::sleep(Duration::from_millis(1100)).await;
            assert!(!sender.is_finished(),"the test must exercise queue backpressure");
            let mut ends=Vec::new();
            if let Work::Lottery{value,..}=first {ends.push(policy::end_at(&value));}
            while let Some(Work::Lottery{value,..})=rx.recv().await {ends.push(policy::end_at(&value));}
            sender.await.unwrap().unwrap();assert_eq!(ends.len(),4);
            assert!(ends.iter().all(|end|*end==ends[0]),"one response must keep the same deadline despite queue wait: {ends:?}");
        });
    }
    // 挂住房间 45 的天选请求，同时等待房间 47 完成红包请求的发送，再调整连接上限并停止监控。
    // 单个慢响应不能占住整个监控请求队列，也不能让退出流程等待该响应。
    #[test]fn slow_room_reads_do_not_delay_other_rooms_or_pause(){
        use std::io::{Read,Write};
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
        let endpoint=format!("http://{}",listener.local_addr().unwrap());
        let server_done=Arc::new(AtomicBool::new(false));let flag=server_done.clone();
        let requests=Arc::new(Mutex::new(Vec::<String>::new()));let received=requests.clone();
        let server=std::thread::spawn(move||{
            let mut clients=Vec::new();
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream,_))=>{let received=received.clone();let flag=flag.clone();clients.push(std::thread::spawn(move||{
                        // Windows 接受的套接字继承监听端的非阻塞模式，先切回阻塞读取请求。
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                        let mut input=Vec::new();let mut buffer=[0;4096];
                        while !input.windows(4).any(|v|v==b"\r\n\r\n") {let count=stream.read(&mut buffer).unwrap_or(0);if count==0||input.len()>65536{return;}input.extend_from_slice(&buffer[..count]);}
                        let request=String::from_utf8_lossy(&input).lines().next().unwrap_or("").to_string();
                        received.lock().unwrap().push(request.clone());
                        let data=if request.contains("getRoomBaseInfo") {
                            let rows=(1..=47).map(|id|(id.to_string(),json!({"room_id":id,"uid":id+100,"uname":format!("room{id}"),"live_status":if id>=45{1}else{0}}))).collect::<serde_json::Map<_,_>>();
                            json!({"by_room_ids":rows})
                        }else if request.contains("Anchor/Check")&&request.contains("roomid=45") {
                            while !flag.load(Ordering::Relaxed){std::thread::sleep(Duration::from_millis(5));}return;
                        }else if request.contains("Anchor/Check") {json!({})}
                        else if request.contains("RedPocketActiveList") {json!({"list":[]})}
                        else if request.contains("/nav") {json!({"wbi_img":{"img_url":"https://i0.hdslb.com/7cd084941338484aae1ad9425b84077c.png","sub_url":"https://i0.hdslb.com/4932caff0ff746eab6f01bf08b70ac45.png"}})}
                        else if request.contains("getDanmuInfo") {json!({"host_list":[]})}
                        else {panic!("unexpected request: {request}");};
                        let body=json!({"code":0,"data":data}).to_string();
                        let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body);
                        let _=stream.write_all(response.as_bytes());
                    }));},
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>std::thread::sleep(Duration::from_millis(5)),
                    Err(e)=>panic!("mock accept failed: {e}"),
                }
            }
            for client in clients {client.join().unwrap();}
        });
        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let outcome=rt.block_on(async {
            let stop=Arc::new(AtomicBool::new(false));let api=Api::new(String::new(),stop.clone())?.with_test_endpoint(endpoint);
            let config=runtime_config(Config{rooms:(1..=47).collect(),websocket_limit:0,result_check_enabled:false,..Default::default()});
            let view=Arc::new(Mutex::new(crate::model::View::default()));let (tx,_rx)=mpsc::channel(64);let (result_tx,_results)=mpsc::channel(64);
            let monitor=monitor_rooms(&config,&api,1,&stop,&view,tx,result_tx);tokio::pin!(monitor);
            let observed=tokio::time::timeout(Duration::from_secs(3),async {
                loop {
                    let ready={let rows=requests.lock().unwrap();rows.iter().any(|r|r.contains("RedPocketActiveList")&&r.contains("room_id=47"))};
                    if ready {break;}
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            tokio::pin!(observed);
            let mut result=tokio::select! {result=&mut monitor=>Err(anyhow::anyhow!("monitor exited early: {result:?}")),result=&mut observed=>result.context("fast room blocked behind stalled room")};
            if result.is_ok() {
                // 调高连接上限后，两秒内应观察到弹幕节点查询，无需等待下一轮活动查询或慢请求返回。
                config.lock().unwrap().websocket_limit=1;
                let started=tokio::time::timeout(Duration::from_secs(2),async {
                    loop {if requests.lock().unwrap().iter().any(|r|r.contains("getDanmuInfo")){break;}tokio::time::sleep(Duration::from_millis(10)).await;}
                });
                result=tokio::select! {result=&mut monitor=>Err(anyhow::anyhow!("monitor exited before connection: {result:?}")),result=started=>result.context("new connection waited for polling")};
            }
            stop.store(true,Ordering::Relaxed);
            let shutdown=tokio::time::timeout(Duration::from_secs(1),&mut monitor).await.context("pause blocked behind stalled room")?;
            shutdown?;
            result.with_context(||format!("mock requests={:?}, logs={:?}",requests.lock().unwrap(),view.lock().unwrap().logs))?;
            let snapshots=view.lock().unwrap().rooms.clone();ensure!(snapshots.len()==47&&snapshots.iter().all(|r|r.live.is_some()),"batch status was not published promptly");
            Ok::<_,anyhow::Error>(())
        });
        server_done.store(true,Ordering::Relaxed);server.join().unwrap();outcome.unwrap();
        let rows=requests.lock().unwrap();
        assert_eq!(rows.iter().filter(|r|r.contains("getRoomBaseInfo")).count(),1);
        assert!(!rows.iter().any(|r|r.contains("room_init")||r.contains("getInfoByRoom")),"batch must replace per-room metadata reads");
        assert!(rows.iter().filter(|r|r.contains("Anchor/Check")||r.contains("RedPocketActiveList")).all(|r|[45,46,47].iter().any(|id|r.contains(&format!("roomid={id}&_="))||r.contains(&format!("room_id={id} ")))));
    }
    // 两种补查途径都排除发现、跳过和明确拒绝的记录。提交未知改为明确拒绝后须从候选中移除。
    #[test]
    fn result_checks_skip_unjoined_lotteries_and_drop_rejected_submissions() {
        let cfg=Config::default();
        let mut schedule=ResultSchedule::default();
        let mut view=crate::model::View::default();
        let mut room=Room::new(2);
        room.checked=true;
        room.anchor=42;
        for kind in ["anchor","red"] {
            for (id,status) in ["rejected","skipped","found"].into_iter().enumerate() {
                view.records.push(Record{kind:kind.into(),id:id as u64+4,status:status.into(),..sample_row()});
            }
        }
        view.records.push(Record{status:"uncertain".into(),..sample_row()});
        assert_eq!(schedule.next(&cfg,&view,1,100).unwrap().id,3);
        assert_eq!(schedule.pending,[6]);
        assert!(award_history::candidates(&view.records,&[room.clone()],1,100).contains_key(&3));
        view.records[6].status="rejected".into();
        view.records_revision+=1;
        assert!(schedule.next(&cfg,&view,1,101).is_none());
        assert!(schedule.pending.is_empty());
        assert!(award_history::candidates(&view.records,&[room],1,101).is_empty());
    }
    // 在大量已结束记录后放入同号的不同类别和不同账号。裁剪前缀改变下标，再切换账号，
    // 验证索引重建时不会沿用旧行的位置，各活动的计时也互不干扰。
    #[test]
    fn result_index_tracks_revisions_accounts_and_deadlines() {
        let cfg=Config::default();
        let mut schedule=ResultSchedule::default();
        let mut view=crate::model::View::default();
        view.records=(10..5007).map(|id|Record{id,status:"ended".into(),..sample_row()}).collect();
        view.records.extend([sample_row(),Record{kind:"red".into(),..sample_row()},Record{uid:2,..sample_row()}]);
        assert!(schedule.next(&cfg,&view,1,99).is_none());
        assert_eq!(schedule.pending,[4997,4998]);
        let first=schedule.next(&cfg,&view,1,100).unwrap();
        schedule.started(&first,100,30);
        let other=schedule.next(&cfg,&view,1,100).unwrap();
        assert_ne!(first.kind,other.kind);
        schedule.started(&other,100,30);
        view.log("无关日志");
        assert!(schedule.next(&cfg,&view,1,129).is_none());
        view.records.drain(..4997);
        view.records[0].status="lose".into();
        view.records_revision+=1;
        assert_eq!(schedule.next(&cfg,&view,1,130).unwrap().kind,"red");
        assert_eq!(schedule.pending,[1]);
        assert_eq!(schedule.last.len(),1);
        assert!(schedule.next(&cfg,&view,1,86500).is_none());
        assert_eq!(schedule.next(&cfg,&view,2,130).unwrap().uid,2);
        assert_eq!(schedule.pending,[2]);
    }
    #[test]
    fn result_binding_rejects_inconsistent_or_invalid_ids_without_interrupting_monitoring() {
        let row=Record{kind:"red".into(),..sample_row()};
        let mut raw=json!({"winner_info":[{"uid":1}]});
        assert!(bind_result(&sample_row(),&mut raw).is_err());
        bind_result(&row,&mut raw).unwrap();
        assert_eq!(raw["lot_id"],row.id);
        for mut invalid in [json!({"lot_id":3,"id":4}),json!({"id":4}),json!({"room_id":1,"roomid":2}),json!({"lot_id":"bad"}),json!({"lot_id":0}),json!([])] {
            assert!(bind_result(&row,&mut invalid).is_err());
        }
        let view=Arc::new(Mutex::new(crate::model::View::default()));
        let cfg=runtime_config(Config::default());
        let mut ledger=Ledger::default();ledger.rows.push(row.clone());
        let conflict=json!({"room_id":1,"roomid":2,"lot_id":3,"winner_info":[[1]]});
        apply_result(&mut ledger,1,2,"red",&conflict,&view,&cfg).unwrap();
        apply_result(&mut ledger,9,2,"red",&raw,&view,&cfg).unwrap();
        assert_eq!(ledger.rows,[row]);
        assert!(view.lock().unwrap().notifications.is_empty());
    }
    #[tokio::test]
    async fn null_result_is_treated_as_not_published_not_malformed() {
        let mut schedule=ResultSchedule::default();
        let cfg=Config{result_backoff:true,log_responses:true,log_network_result:true,..Default::default()};
        schedule.update(&cfg);
        let first=AtomicBool::new(true);
        let server=local_server(move |_,_|if first.swap(false,Ordering::Relaxed) {Value::Null}
            else {json!({"id":3,"award_num":1,"award_users":[{"uid":1}]})});
        let view=Shared::default();
        view.lock().unwrap().configure_logs(Arc::new(cfg.clone()));
        let api=Api::new(String::new(),Arc::new(AtomicBool::new(false))).unwrap()
            .with_test_endpoint(server.endpoint.clone()).with_logs(view.clone());
        let config=runtime_config(cfg.clone());
        let (row,sent,reply)=query_result(result_api(&api,&config),Record{end:now(),..sample_row()}).await;
        assert_eq!(reply.unwrap(),Value::Null);
        assert!(view.lock().unwrap().logs.iter().any(|line|line.contains("暂未获取到开奖名单")));
        let at=sent.unwrap();
        schedule.started(&row,at,cfg.result_check_seconds);
        assert!(!schedule.ready(&cfg,&row,at+2));
        assert!(schedule.ready(&cfg,&row,at+3));
        let (mut row,_,reply)=query_result(result_api(&api,&config),row).await;
        let mut value=reply.unwrap();
        bind_result(&row,&mut value).unwrap();
        assert_eq!(lottery_result::apply(&mut row,&value),Some(Change::Won));
    }
    #[test]
    fn list_and_pushed_results_share_persistence_and_one_notification() {
        // 仅子进程使用临时数据目录，不改变其他测试或真实账号的存储位置。
        const CHILD:&str="BILI_RESULT_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir=std::env::temp_dir().join(format!("bili-result-{}-{}",std::process::id(),now()));
            std::fs::create_dir(&dir).unwrap();
            let result=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","engine::tests::list_and_pushed_results_share_persistence_and_one_notification"])
                .env(CHILD,&dir).env("LOCALAPPDATA",&dir).output().unwrap();
            assert!(result.status.success(),"{} {}",String::from_utf8_lossy(&result.stdout),String::from_utf8_lossy(&result.stderr));
            assert!(dir.join("BiliLotteryRust/data.db").is_file());
            std::fs::remove_dir_all(dir).unwrap();
            return;
        }
        let dir=std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        assert_eq!(crate::store::dir(),dir.join("BiliLotteryRust"));
        assert!(dir.starts_with(std::env::temp_dir())&&!crate::store::dir().exists());
        let cfg=runtime_config(Config{rooms:vec![2],auto_red:true,..Default::default()});
        let mut room=configured_room(&cfg,2);
        room.name="星河放映厅".into();
        let stop=Arc::new(AtomicBool::new(false));
        let view=Arc::new(Mutex::new(crate::model::View::default()));
        let server=local_server(|_,_|panic!("已开奖活动不能触发详情或参与"));
        let api=Api::new(String::new(),stop.clone()).unwrap().with_test_endpoint(server.endpoint.clone());
        let mut ledger=Ledger::load().unwrap();ledger.attach_view(view.clone());
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        // 先用完整名单判为未中，再用包含本人的部分名单修正。重载账本并重放证据后应只通知一次。
        let list=json!({"lot_id":3,"room_id":2,"user_status":1,"lot_status":2,"award_num":1,"total_num":100,"winners":[[8]]});
        rt.block_on(handle_lottery(&api,&cfg,1,&room,"red",list,&mut ledger,&view,&stop)).unwrap();
        assert_eq!(ledger.rows[0].status,"lose");
        let mut result=json!({"award_num":2,"winner_info":[{"uid":1,"award_name":"电池","gift_num":600}],"proof_complete":false});
        bind_result(&ledger.rows[0],&mut result).unwrap();
        apply_result(&mut ledger,1,2,"red",&result,&view,&cfg).unwrap();
        let revision=view.lock().unwrap().records_revision;
        let mut restored=Ledger::load().unwrap();restored.attach_view(view.clone());
        rt.block_on(handle_lottery(&api,&cfg,1,&room,"red",result,&mut restored,&view,&stop)).unwrap();
        apply_result(&mut restored,1,2,"red",&json!({"lot_id":3,"winner_info":[[1]]}),&view,&cfg).unwrap();
        assert!(server.requests.lock().unwrap().is_empty());
        let state=view.lock().unwrap();
        assert_eq!(state.records_revision,revision);
        assert_eq!(state.records[0].status,"win");
        assert!(state.records[0].detail.contains("6 电池"));
        assert_eq!(state.notifications.len(),1);
        assert_eq!(state.notifications[0].title,"中奖提醒");
        assert_eq!(state.notifications[0].body,format!("星河放映厅 · {} · {}",state.records[0].display_title(),state.records[0].detail));
        assert_eq!(state.notifications[0].kind.target(),crate::notification::Target::Record(crate::notification::RecordId::new(&state.records[0])));
        assert_eq!(state.logs.iter().filter(|log|log.event==LogEvent::Win && log.contains("6 电池")).count(),1);
        assert!(state.logs.iter().any(|log|log.event==LogEvent::Win && log.contains("中奖：主播 星河放映厅 · 抽奖 3 · ")));
        let draws:Vec<_>=state.logs.iter().filter(|log|log.event==LogEvent::Winners).collect();
        assert!(draws.iter().any(|log|log.contains("完整名单 1 人") && log.contains("UID 8")));
        assert_eq!(draws.iter().filter(|log|log.contains("6 电池") && log.contains("UID 1（本人）")).count(),1);
        drop(state);
        // 重放时仅补充类型，持久化后不再次提醒，也不改写个人所得。
        let typed=json!({"lot_id":3,"rp_type":3,"winner_info":[[1]]});
        apply_result(&mut restored,1,2,"red",&typed,&view,&cfg).unwrap();
        apply_result(&mut restored,1,2,"red",&typed,&view,&cfg).unwrap();
        let saved=Ledger::load().unwrap();
        assert_eq!(saved.rows[0].display_title(),"电池红包");
        assert!(saved.rows[0].detail.contains("6 电池"));
        assert_eq!(view.lock().unwrap().records_revision,revision+1);
        for list in [json!({"lot_id":4,"user_status":1}),json!({"lot_id":4,"rp_type":4})] {
            rt.block_on(handle_lottery(&api,&cfg,1,&room,"red",list,&mut restored,&view,&stop)).unwrap();
        }
        let saved=Ledger::load().unwrap();
        let joined=saved.find(1,2,"red",4).unwrap();
        assert_eq!(joined.status,"joined");
        assert_eq!(joined.display_title(),"亲密度红包");
        restored.put(Record{kind:"red".into(),id:5,status:"found".into(),end:0,
            detail:"弹幕发现，等待接口核实".into(),..sample_row()}).unwrap();
        for invalid in [json!({"lot_id":5,"winners":[{}]}),json!({"lot_id":5,"room_id":9,"winners":[[8]]})] {
            apply_result(&mut restored,1,2,"red",&invalid,&view,&cfg).unwrap();
            assert_eq!(restored.find(1,2,"red",5).unwrap().status,"found");
        }
        let draw=json!({"lot_id":5,"award_num":7,"winners":[[2],[3],[4],[5],[6],[7],[8]]});
        apply_result(&mut restored,1,2,"red",&draw,&view,&cfg).unwrap();
        let saved=Ledger::load().unwrap();
        let archived=saved.find(1,2,"red",5).unwrap();
        assert_eq!(archived.status,"ended");
        assert_eq!(crate::lottery_display::record_destination(archived,now()),crate::lottery_display::RecordPage::Ended);
        assert_eq!(view.lock().unwrap().notifications.len(),1);
        assert!(server.requests.lock().unwrap().is_empty());
    }
    #[test]fn result_schedule_hot_updates_reorder_each_record_and_reenable(){
        let mut cfg=Config{result_backoff:false,..Default::default()};let mut schedule=ResultSchedule::default();let row=sample_row();schedule.update(&cfg);
        assert!(schedule.ready(&cfg,&row,100));schedule.started(&row,100,cfg.result_check_seconds);
        assert!(!schedule.ready(&cfg,&row,129));assert!(schedule.ready(&cfg,&row,130));
        cfg.result_check_seconds=60;schedule.update(&cfg);assert!(!schedule.ready(&cfg,&row,159));assert!(schedule.ready(&cfg,&row,160));
        cfg.result_check_seconds=10;schedule.update(&cfg);assert!(!schedule.ready(&cfg,&row,109));assert!(schedule.ready(&cfg,&row,110));
        let mut other=row.clone();other.id=4;assert!(schedule.ready(&cfg,&other,100));
        cfg.result_check_enabled=false;schedule.update(&cfg);assert!(!schedule.ready(&cfg,&row,1000));
        cfg.result_check_enabled=true;schedule.update(&cfg);assert!(schedule.ready(&cfg,&row,105));
        assert!(!schedule.ready(&cfg,&row,86500));let mut won=row.clone();won.status="win".into();assert!(!schedule.ready(&cfg,&won,200));
        schedule.started(&row,86499,cfg.result_check_seconds);
        let view=crate::model::View{records:vec![row],..Default::default()};
        assert!(schedule.next(&cfg,&view,1,86500).is_none());assert!(schedule.due.is_empty()&&schedule.last.is_empty());
    }
    #[test]fn restored_expired_records_never_issue_result_requests(){
        let server=local_server(|request,_|{
            assert!(request.contains("RedPocketGetWinners")&&request.contains("lot_id=4"),"expired record issued a query: {request}");
            json!({"lot_id":4,"winner_list":[]})
        });
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();rt.block_on(async {
            let stop=Arc::new(AtomicBool::new(false));let api=Api::new(String::new(),stop.clone()).unwrap().with_test_endpoint(server.endpoint.clone());
            let config=runtime_config(Config{websocket_limit:0,..Default::default()});let time=now();
            let mut rows=(10..110).map(|id|Record{id,kind:if id%2==0{"red"}else{"anchor"}.into(),end:time-crate::ledger::RESULT_RECOVERY_SECONDS,..sample_row()}).collect::<Vec<_>>();
            rows.push(Record{id:4,kind:"red".into(),end:time-1,..sample_row()});
            let view=Arc::new(Mutex::new(crate::model::View{records:rows,..Default::default()}));let (tx,_work)=mpsc::channel(64);let (result_tx,mut results)=mpsc::channel(64);
            let monitor=monitor_rooms(&config,&api,1,&stop,&view,tx,result_tx);tokio::pin!(monitor);
            let received=tokio::time::timeout(Duration::from_secs(3),async {
                tokio::select! {result=&mut monitor=>panic!("monitor stopped early: {result:?}"),event=results.recv()=>event}
            }).await.unwrap();assert!(matches!(received,Some(Work::Result{kind,value,..}) if kind=="red"&&value["lot_id"]==4));
            stop.store(true,Ordering::Relaxed);tokio::time::timeout(Duration::from_secs(1),monitor).await.unwrap().unwrap();
        });
        assert_eq!(server.requests.lock().unwrap().len(),1);
    }
    #[test]fn queued_result_request_expires_before_sending(){
        let server=local_server(|request,_|{assert!(request.contains("prime"),"expired request escaped its deadline: {request}");json!({})});
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();rt.block_on(async {
            let api=Api::new(String::new(),Arc::new(AtomicBool::new(false))).unwrap().with_test_endpoint(server.endpoint.clone());
            api.get(LIVE,"/prime",&[]).await.unwrap();api.set_request_gap_ms(1500);
            // 上一次放行后需间隔 1.5 秒，补查窗口最多还剩一秒。回环服务应只收到预热请求。
            let row=Record{kind:"red".into(),end:now()-crate::ledger::RESULT_RECOVERY_SECONDS+1,..sample_row()};
            let response=tokio::time::timeout(Duration::from_secs(3),api.before(row.result_deadline()).get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners",&[("lot_id",row.id.to_string())])).await.unwrap();
            assert_eq!(response.unwrap_err().to_string(),"抽奖已结束，取消请求");
        });assert_eq!(server.requests.lock().unwrap().len(),1);
    }
    #[test]fn http_result_switch_preserves_expiry_and_websocket_win_evidence(){
        let cfg=Config{result_check_enabled:false,..Default::default()};let mut schedule=ResultSchedule::default();schedule.update(&cfg);let mut row=sample_row();
        assert!(!schedule.ready(&cfg,&row,200));assert!(!row.result_expired(86499));assert!(row.result_expired(86500));
        row.status="result_unknown".into();assert_eq!(lottery_result::apply(&mut row,&json!({"award_users":[{"uid":1}]})),Some(Change::Won));assert_eq!(row.status,"win");assert!(!row.result_expired(90000));
        assert_eq!(lottery_result::apply(&mut row,&json!({"award_users":[{"uid":1}]})),None,"重复中奖证据不应再次触发提醒");
        row=Record{kind:"red".into(),..sample_row()};assert_eq!(lottery_result::apply(&mut row,&json!({"winner_list":[{"uid":9}]})),None);assert_eq!(row.status,"joined");assert_eq!(lottery_result::apply(&mut row,&json!({"winner_list":[{"uid":1}]})),Some(Change::Won));
        assert_eq!(lottery_result::apply(&mut row,&json!({"winner_list":[{"uid":1}]})),None);
    }
    // 普通错误即使文案与本地取消相同也要可见，带上下文的本地取消仍按实际错误类型分类。
    #[test]fn optional_logs_read_hot_config_and_keep_errors_visible(){
        let config=runtime_config(Config::default());let view=Arc::new(Mutex::new(crate::model::View::default()));
        for event in [LogEvent::Discovery,LogEvent::Skipped,LogEvent::Room] {event_log(&view,event,"visible");}
        assert_eq!(view.lock().unwrap().logs.len(),3);
        {let mut cfg=config.lock().unwrap();cfg.log_discovery=false;cfg.log_skipped=false;cfg.log_room_events=false;cfg.result_check_enabled=false;}
        view.lock().unwrap().configure_logs(config.lock().unwrap().config.clone());
        for event in [LogEvent::Discovery,LogEvent::Skipped,LogEvent::Room] {event_log(&view,event,"hidden");}
        event_log(&view,LogEvent::Always,"network/safety/win");assert_eq!(view.lock().unwrap().logs.len(),4);
        for reason in ["网络连接失败或超时","资格字段缺失","弹幕认证失败","提交网络异常，结果未知；不自动重提","监控已暂停"] {
            assert_eq!(skip_event(&anyhow::anyhow!(reason)),LogEvent::Always);
        }
        let local=anyhow::Error::new(LocalCancellation("本地取消文案可独立调整")).context("复核失败");
        assert_eq!(skip_event(&local),LogEvent::Skipped);
        config.lock().unwrap().log_skipped=true;
        view.lock().unwrap().configure_logs(config.lock().unwrap().config.clone());
        event_log(&view,LogEvent::Skipped,"restored");assert_eq!(view.lock().unwrap().logs.len(),5);
    }
    // 弹幕高峰下同一房间的队列繁忙提醒每分钟最多一条，其他房间和到期后恢复提醒。
    #[test]fn busy_queue_warning_is_throttled_per_room_per_minute(){
        let mut busy=HashMap::new();
        assert!(busy_warning_due(&mut busy,10,1000));
        assert!(!busy_warning_due(&mut busy,10,1030));
        assert!(!busy_warning_due(&mut busy,10,1059));
        assert!(busy_warning_due(&mut busy,10,1060));
        assert!(busy_warning_due(&mut busy,20,1000),"不同房间独立计时");
    }
    #[test]fn repeated_red_pushes_share_one_slot_without_hiding_a_new_generation(){
        let (tx,rx)=mpsc::channel(8);
        let mut recent=RecentHints::default();
        let mut room=Room::new(12);
        for i in 0..200 {
            let cmd=if i%2==0 {"POPULARITY_RED_POCKET_START"}else{"POPULARITY_RED_POCKET_NEW"};
            assert!(recent.enqueue(&tx,socket_hint(&room,cmd,&json!({"lot_id":7})).unwrap(),100+i%5));
        }
        assert_eq!(rx.len(),1);
        room.generation+=1;
        for time in [104,109] {
            assert!(recent.enqueue(&tx,socket_hint(&room,"POPULARITY_RED_POCKET_NEW",&json!({"lot_id":7})).unwrap(),time));
        }
        assert_eq!(rx.len(),3);
    }
    #[test]fn hints_leave_capacity_for_verified_lotteries(){
        let (tx,mut rx)=mpsc::channel(8);
        let room=Room::new(12);
        let hint=||Work::Hint{room:room.clone(),kind:"red",value:json!({"lot_id":1})};
        for _ in 0..6 {assert!(try_queue_hint(&tx,hint()));}
        assert!(!try_queue_hint(&tx,hint()));
        for id in 2..=3 {assert!(tx.try_send(Work::Lottery{room:room.clone(),kind:"red",value:json!({"lot_id":id})}).is_ok());}
        assert!(rx.try_recv().is_ok());
        assert!(!try_queue_hint(&tx,hint()));
    }
    #[test]fn red_burst_prioritizes_urgent_entries_before_batch_cap(){
        let later=json!({"lot_id":1,"end_time":1600});
        let mut rows=vec![later;105];
        rows.extend((2..=105).map(|id|json!({"lot_id":id,"end_time":1600})));
        rows.push(json!({"lot_id":106,"end_time":1030,"user_status":1}));
        rows.push(json!({"lot_id":106,"end_time":1030}));
        rows.push(json!({"lot_id":107,"end_time":1020}));
        prioritize_red_rows(&mut rows,12,1000);
        assert_eq!(rows.len(),100);
        assert_eq!(num(&rows[0]["lot_id"]),107);
        assert_eq!(num(&rows[1]["user_status"]),1);
        assert_eq!(num(&rows[2]["lot_id"]),106);
        assert_eq!(rows.iter().filter(|row|num(&row["lot_id"])==1).count(),1);
    }
    #[test]fn policy_skips_distinguish_known_conditions_from_unsafe_payloads(){
        for (kind,v) in [
            ("anchor",json!({"join_type":1})),
            ("anchor",json!({"join_type":2,"require_type":1})),
            ("anchor",json!({"join_type":0,"gift_num":1})),
            ("red",json!({"receive_type":1})),
            ("red",json!({"receive_type":0,"rp_type":3,"join_requirement":2,"_fans":false})),
            ("red",json!({"receive_type":0,"rp_type":3,"join_requirement":0,"need_buy":true})),
            ("red",json!({"receive_type":0,"rp_type":3,"join_requirement":0,"gift_num":1})),
        ] {
            let error=if kind=="anchor"{policy::anchor_free(&v)}else{policy::red_free(&v,v["_fans"]==true)}.unwrap_err();
            assert!(matches!(policy_event(error),LogEvent::Skipped),"{kind}: {v}");
        }
        for (kind,v) in [
            ("anchor",json!({})),("anchor",json!({"join_type":0,"gift_num":"unknown"})),
            ("anchor",json!({"join_type":0})),("anchor",json!({"join_type":0,"require_type":99})),
            ("red",json!({})),("red",json!({"receive_type":0,"rp_type":3,"join_requirement":99})),
            ("red",json!({"receive_type":0,"rp_type":3,"join_requirement":0,"need_buy":"unknown"})),
        ] {
            let error=if kind=="anchor"{policy::anchor_free(&v)}else{policy::red_free(&v,false)}.unwrap_err();
            assert!(matches!(policy_event(error),LogEvent::Always),"{kind}: {v}");
        }
    }
    #[tokio::test]
    async fn invalid_red_need_follow_never_reaches_participation_post() -> Result<()> {
        let dir=std::env::temp_dir().join(format!("bili-invalid-follow-{}-{}",std::process::id(),now()));
        std::fs::create_dir(&dir)?;
        let mut ledger=Ledger::open(&dir)?;
        let cfg=runtime_config(Config{rooms:vec![12],auto_red:true,auto_follow:true,..Default::default()});
        let mut room=configured_room(&cfg,12);room.anchor=77;
        for (index,value) in [json!(null),json!(2),json!(-1),json!("unknown"),json!([]),json!({})].into_iter().enumerate() {
            let id=200+index as u64;
            let mut packet=json!({"lot_id":id,"room_id":12,"end_time":now()+600,"join_requirement":0,"receive_type":0,"rp_type":3});
            packet["need_follow"]=value;
            let detail=packet.clone();
            let server=local_server(move |request,_| {
                if request.contains("RedPocketGetInfo") {json!([detail])} else {json!({})}
            });
            let stop=Arc::new(AtomicBool::new(false));
            let api=Api::new(String::new(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
            let view=Shared::default();
            handle_lottery(&api,&cfg,1,&room,"red",packet,&mut ledger,&view,&stop).await?;
            let row=ledger.find(1,12,"red",id).context("invalid need_follow row missing")?;
            assert_eq!(row.status,"skipped","invalid need_follow must be conservatively skipped");
            let requests=server.requests.lock().unwrap();
            assert!(requests.iter().all(|request|request.starts_with("GET ")),"unexpected participation request: {requests:?}");
            assert_eq!(requests.iter().filter(|request|request.starts_with("POST ")).count(),0,"invalid need_follow issued POST: {requests:?}");
        }
        drop(ledger);std::fs::remove_dir_all(dir)?;Ok(())
    }
    #[test]fn skipped_logs_compare_persisted_status_and_reason(){
        let mut row=sample_row();row.status="skipped".into();row.detail="仅监控，自动参与未开启".into();
        assert!(changed_skip(None,&row));assert!(!changed_skip(Some(&row),&row));
        let mut repeated=row.clone();repeated.updated=999;assert!(!changed_skip(Some(&row),&repeated));
        repeated.detail="奖品名称命中排除关键词".into();assert!(changed_skip(Some(&row),&repeated));
        repeated=row.clone();repeated.status="found".into();assert!(changed_skip(Some(&repeated),&row));
        let mut ledger=Ledger::default();ledger.rows=vec![row.clone()];let config=runtime_config(Config{log_skipped:false,..Default::default()});let view=Arc::new(Mutex::new(crate::model::View::default()));
        // 相同记录在访问存储前返回，因此本测试既不写真实历史文件，也不使用网络。
        view.lock().unwrap().configure_logs(config.lock().unwrap().config.clone());
        let mut entry=ledger.entry(1,2,"anchor",3).unwrap();
        skip_row(&mut entry,&view,row.clone(),Some(&row),LocalCancellation(crate::ledger::MONITOR_ONLY).into()).unwrap();assert_eq!(ledger.rows,vec![row]);assert!(view.lock().unwrap().logs.is_empty());
    }
    // 这里验证下一次发现是否允许重新判断。发送标记决定是否保留防重状态，用例本身不会发起重试。
    #[test]fn participation_failure_retries_only_when_post_never_started(){
        let mut row=Record{status:"uncertain".into(),end:now()+600,updated:now(),..sample_row()};
        for message in ["监控已暂停","缺少CSRF凭据","设置关闭","签名GET失败"] {
            finish_join(&mut row,Err(anyhow::anyhow!(message)),false);
            assert_eq!(row.status,"skipped");assert!(!submitted(&row.status));assert_eq!(row.detail,message);
        }
        finish_join(&mut row,Err(anyhow::anyhow!("提交网络异常")),true);
        assert_eq!(row.status,"uncertain");assert!(submitted(&row.status));
        finish_join(&mut row,Ok(json!({})),true);
        assert_eq!(row.status,"joined");assert!(submitted(&row.status));
    }
    #[test]fn runtime_updates_replace_rooms_and_validate_before_publication(){
        let shared=runtime_config(Config{rooms:vec![12],..Default::default()});
        publish_config(&shared,Config{rooms:vec![99],request_gap_ms:4200,auto_anchor:true,websocket_limit:0,offline_poll_seconds:40,..Default::default()}).unwrap();
        let current=shared.lock().unwrap().clone();assert_eq!(current.rooms,vec![99]);assert!(current.auto_anchor);assert_eq!(current.websocket_limit,0);assert_eq!(current.offline_poll_seconds,40);assert_eq!(current.request_gap_ms,4200);
        assert!(publish_config(&shared,Config{exclude_keywords:"x".repeat(501),..Default::default()}).is_err());assert!(shared.lock().unwrap().auto_anchor);
    }
    #[test]fn live_guards_observe_switches_and_filters(){
        let shared=runtime_config(Config{rooms:vec![12],auto_anchor:true,auto_follow:true,..Default::default()});let room=configured_room(&shared,12);let v=json!({"require_type":1});let end=now()+600;
        assert!(write_guard(&shared,&room,"anchor","奖品",end,true,&v).is_ok());
        shared.lock().unwrap().auto_follow=false;
        assert!(write_guard(&shared,&room,"anchor","奖品",end,true,&v).is_err());assert!(write_guard(&shared,&room,"anchor","奖品",end,false,&v).is_ok());
        shared.lock().unwrap().auto_anchor=false;assert!(write_guard(&shared,&room,"anchor","奖品",end,false,&v).is_err());
        {let mut cfg=shared.lock().unwrap();cfg.auto_anchor=true;cfg.ignore_follow=true;}
        assert!(write_guard(&shared,&room,"anchor","奖品",end,false,&v).is_err());
    }
    #[test]
    fn confirmed_offline_blocks_queued_discovery_and_writes_across_aliases() {
        let cfg=runtime_config(Config{rooms:vec![631,41682],auto_anchor:true,auto_red:true,auto_follow:true,..Default::default()});
        let mut rooms=Vec::new();sync_rooms(&mut rooms,&cfg.lock().unwrap());
        let status=|live|RoomInfo{id:41682,anchor:77,name:String::new(),title:None,live_time:None,live};
        for room in &mut rooms {
            assert!(publish_room_identity(&cfg,room,&status(1)));
            apply_room_info(room,status(1),&cfg.lock().unwrap(),100);
        }
        let queued=rooms[0].clone();
        let mut manual=queued.clone();manual.manual=true;
        let allowed=|room:&Room,kind:&str,follow|write_guard(&cfg,room,kind,"奖品",now()+600,follow,&json!({})).is_ok();
        let old=std::time::Instant::now();
        for (offset,live) in [(1,0),(2,2)] {
            cfg.lock().unwrap().offline_red=false;
            assert!(publish_room_identity_at(&cfg,&mut rooms[1],&status(live),old+Duration::from_secs(offset)));
            assert!(!publish_room_identity_at(&cfg,&mut rooms[0],&status(1),old));
            assert!(room_current(&cfg.lock().unwrap(),&queued));
            assert!(next_poll(&rooms,&HashSet::new(),100,&cfg.lock().unwrap()).is_none());
            for kind in ["anchor","red"] {
                assert!(!discovery_current(&cfg.lock().unwrap(),&queued,kind));
                assert!(!lottery_current(&cfg.lock().unwrap(),&queued,kind,&json!({"id":1})));
                assert!(!allowed(&queued,kind,true)&&!allowed(&queued,kind,false));
                assert!(allowed(&manual,kind,false));
            }
            assert!(lottery_current(&cfg.lock().unwrap(),&queued,"anchor",&json!({"id":1,"award_users":[{"uid":7}]})));
            assert!(lottery_current(&cfg.lock().unwrap(),&queued,"red",&json!({"lot_id":2,"user_status":1})));
            cfg.lock().unwrap().offline_red=true;
            assert!(discovery_current(&cfg.lock().unwrap(),&queued,"red"));
            assert!(allowed(&queued,"red",false)&&!allowed(&queued,"anchor",false));
        }
        assert!(publish_room_identity_at(&cfg,&mut rooms[1],&status(1),old+Duration::from_secs(3)));
        assert!(allowed(&queued,"anchor",false));
        publish_config(&cfg,Config::default()).unwrap();
        assert!(cfg.lock().unwrap().room_live.is_empty());
    }
    // 用单槽队列依次验证容量恢复后的顺序、主动停止时的正常放弃和接收端意外退出时的错误。
    #[tokio::test]async fn result_pressure_waits_in_order_and_distinguishes_stop_and_close(){
        let (tx,mut rx)=mpsc::channel(1);
        let stop=AtomicBool::new(false);
        let event=|room|Work::Result{room,kind:"red".into(),value:Value::Null};
        assert!(send_result(&tx,event(1),&stop).await.unwrap());
        let second=send_result(&tx,event(2),&stop);
        tokio::pin!(second);
        assert!(tokio::time::timeout(Duration::from_millis(10),&mut second).await.is_err());
        assert!(matches!(rx.recv().await,Some(Work::Result{room:1,..})));
        assert!(second.await.unwrap());
        assert!(matches!(rx.recv().await,Some(Work::Result{room:2,..})));
        assert!(send_result(&tx,event(3),&stop).await.unwrap());
        let (stopped,_)=tokio::join!(tokio::time::timeout(Duration::from_millis(500),send_result(&tx,event(4),&stop)),async {
            tokio::task::yield_now().await;stop.store(true,Ordering::Relaxed);
        });
        assert!(!stopped.unwrap().unwrap());
        drop(rx);stop.store(false,Ordering::Relaxed);
        assert!(send_result(&tx,event(5),&stop).await.is_err());
    }
    #[test]
    fn offline_red_tracks_activity_without_changing_live_status() {
        let cfg=Config{offline_red:true,red_poll_seconds:60,offline_poll_seconds:240,..Default::default()};
        let status=|live|RoomInfo{id:12,anchor:77,name:String::new(),title:None,live_time:None,live};
        let found=PollOutcome{anchor:None,red:Some(Ok(true))};
        let empty=PollOutcome{anchor:None,red:Some(Ok(false))};
        for live in [0,2] {
            let mut room=Room::new(12);
            apply_room_info(&mut room,status(1),&cfg,100);
            found.schedule(&mut room,&cfg,101);
            apply_room_info(&mut room,status(live),&cfg,110);
            assert_eq!(room.due(),0);
            assert!(room.wants_socket()&&room.accepts_hint(true)&&!room.accepts_hint(false));
            found.schedule(&mut room,&cfg,111);
            assert_eq!((room.live,room.due(),room.status_next),(live,171,350));
            assert!(!went_live(&room,&status(live))&&went_live(&room,&status(1)));
            PollOutcome{anchor:None,red:Some(Err(anyhow::anyhow!("timeout")))}.schedule(&mut room,&cfg,171);
            assert!(room.wants_socket());
            assert_eq!(room.due(),231);
            room.hint(true,190);
            empty.schedule(&mut room,&cfg,191);
            assert!(room.wants_socket()&&room.due()==0);
            poll_started(std::slice::from_mut(&mut room),12);
            empty.schedule(&mut room,&cfg,192);
            assert_eq!((room.due(),room.status_next),(432,350));
            assert!(!room.wants_socket());
            found.schedule(&mut room,&cfg,432);
            assert!(room.wants_socket());
            assert_eq!(room.due(),492);
            apply_room_info(&mut room,RoomInfo{anchor:78,..status(live)},&cfg,440);
            assert!(!room.wants_socket());
            assert_eq!(room.due(),0);
        }
    }

    #[test]
    fn offline_red_settings_preserve_elapsed_time_and_disable_pending_hints() {
        let cfg=Config{offline_red:true,red_poll_seconds:60,offline_poll_seconds:240,..Default::default()};
        let mut room=Room::new(12);
        apply_room_info(&mut room,RoomInfo{id:12,anchor:77,name:String::new(),title:None,live_time:None,live:2},&cfg,100);
        let found=PollOutcome{anchor:None,red:Some(Ok(true))};
        found.schedule(&mut room,&cfg,100);
        let faster=Config{red_poll_seconds:30,..cfg.clone()};
        timing::reschedule(&mut room,&cfg,&faster,115);
        assert_eq!((room.due(),room.status_next),(130,340));
        let shorter=Config{red_poll_seconds:120,offline_poll_seconds:45,..cfg.clone()};
        timing::reschedule(&mut room,&faster,&shorter,116);
        assert_eq!((room.due(),room.status_next),(145,145));
        room.hint(true,117);
        let disabled=Config{offline_red:false,..shorter.clone()};
        timing::reschedule(&mut room,&shorter,&disabled,118);
        found.schedule(&mut room,&disabled,119);
        assert!(!room.urgent()&&!room.wants_socket());
        assert_eq!(room.due(),u64::MAX);
        timing::reschedule(&mut room,&disabled,&shorter,120);
        assert!(!room.wants_socket());
        assert_eq!(room.due(),0);
    }

    #[tokio::test]
    async fn offline_red_only_polls_valid_active_packets_and_never_checks_anchor() -> Result<()> {
        let server=local_server(|request,_| {
            assert!(request.starts_with("GET ")&&request.contains("RedPocketActiveList"));
            if request.contains("room_id=12") {json!({"list":[null,{"lot_id":3,"time":90},null,
                {"lot_id":8,"winner_list":[{"uid":7}]}]})}
            else {json!({"list":[{"lot_id":4,"lot_status":2},{"lot_id":5,"time":0},
                {"lot_id":6,"winner_list":[{"uid":7}]},{"lot_id":7,"room_id":99}]})}
        });
        let api=Api::new(String::new(),Arc::new(AtomicBool::new(false)))?.with_test_endpoint(server.endpoint.clone());
        let cfg=Config{rooms:vec![12,13],offline_red:true,websocket_limit:0,..Default::default()};
        let config=runtime_config(cfg.clone());
        let (tx,mut rx)=mpsc::channel(8);
        for (id,live) in [(12,0),(13,2)] {
            let mut room=configured_room(&config,id);
            apply_room_info(&mut room,RoomInfo{id,anchor:77,name:String::new(),title:None,live_time:None,live},&cfg,100);
            let result=poll_room(&api,&room,&tx,&config).await;
            assert!(result.anchor.is_none());
            result.schedule(&mut room,&cfg,100);
            assert_eq!(room.due(),if id==12 {160}else{340});
            assert_eq!(room.red_active,id==12);
        }
        assert!(matches!(rx.try_recv(),Ok(Work::Lottery{kind:"red",value,..}) if value["lot_id"]==3));
        assert!(matches!(rx.try_recv(),Ok(Work::Lottery{kind:"red",value,..}) if value["lot_id"]==8&&value["winner_list"][0]["uid"]==7));
        let disabled=Config{offline_red:false,..cfg.clone()};
        publish_config(&config,disabled)?;
        let mut room=configured_room(&config,12);
        apply_room_info(&mut room,RoomInfo{id:12,anchor:77,name:String::new(),title:None,live_time:None,live:0},&cfg,200);
        assert!(poll_room(&api,&room,&tx,&config).await.red.is_none());
        assert_eq!(server.requests.lock().unwrap().len(),2);
        Ok(())
    }

    #[test]fn poll_results_reset_idle_and_back_off_only_the_failed_kind(){
        let cfg=Config{poll_seconds:10,red_poll_seconds:12,idle_enabled:true,idle_after_seconds:60,..Default::default()};
        let mut room=Room::new(1);room.live=1;room.checked=true;room.last_red=1;
        let failed=||Some(Err(anyhow::anyhow!("offline")));
        PollOutcome{anchor:failed(),red:Some(Ok(true))}.schedule(&mut room,&cfg,500);
        assert_eq!((room.next,room.red_next,room.last_red),(530,512,500));
        assert!(!timing::update_idle(&mut room,&cfg,500,false));
        PollOutcome{anchor:Some(Ok(false)),red:failed()}.schedule(&mut room,&cfg,520);
        assert_eq!((room.next,room.red_next,room.last_red),(530,550,500));
        PollOutcome{anchor:None,red:Some(Ok(false))}.schedule(&mut room,&cfg,521);
        assert_eq!((room.next,room.red_next,room.last_red),(530,533,500));
    }
    // 把关键词分别放到奖品数量、单个名称长度和总展示长度的截断点之外，筛选仍应命中完整奖池。
    #[test]fn full_pool_matches_beyond_every_display_limit(){
        for (count,width,prefix) in [(12,1,0),(0,1,36),(6,30,0)] {
            let mut gifts=vec![json!({"gift_name":"星".repeat(width)});count];
            gifts.push(json!({"giftName":format!("{}兑换券","花".repeat(prefix))}));
            let value=json!({"awardList":gifts});
            let awards=crate::lottery_info::filter_awards(&value);
            assert!(!crate::lottery_info::LotteryInfo::capture("red","",&value).awards.contains("兑换券"));
            let mut cfg=Config{include_keywords:"兑换券".into(),..Default::default()};
            assert_eq!(filter_block(&cfg,&awards,1000,1),None);
            cfg.exclude_keywords="兑换券".into();
            assert!(filter_block(&cfg,&awards,1000,1).unwrap().contains("排除"));
        }
    }
    #[test]fn keyword_separators_and_remaining_boundary(){
        let cfg=Config{auto_anchor:true,min_remaining_seconds:60,exclude_keywords:"手机， 礼物\n现金, ,\r奖券".into(),..Default::default()};
        for title in ["新手机","礼物包","现金红包","奖券"] {assert!(participation_block(&cfg,"anchor",title,200,100).is_some());}
        assert!(participation_block(&cfg,"anchor","实物",160,100).is_none());assert!(participation_block(&cfg,"anchor","实物",159,100).is_some());assert!(participation_block(&cfg,"anchor","实物",100,100).is_some());
    }
    #[test]fn include_keywords_and_fans_club_follow_live_settings(){
        let shared=runtime_config(Config{rooms:vec![12],auto_anchor:true,auto_red:true,include_keywords:"手机，现金\n实物".into(),..Default::default()});let room=configured_room(&shared,12);
        let end=now()+600;let anchor=json!({"require_type":0});
        assert!(write_guard(&shared,&room,"anchor","新手机",end,false,&anchor).is_ok());
        assert!(write_guard(&shared,&room,"anchor","礼物",end,false,&anchor).is_err());
        shared.lock().unwrap().exclude_keywords="手机".into();
        assert!(write_guard(&shared,&room,"anchor","新手机",end,false,&anchor).unwrap_err().to_string().contains("排除"));
        {let mut c=shared.lock().unwrap();c.include_keywords=" ,，\n ".into();c.exclude_keywords.clear();}
        assert!(write_guard(&shared,&room,"anchor","礼物",end,false,&anchor).is_ok());
        let red=json!({"join_requirement":2,"receive_type":0,"rp_type":3,"_fans":true});
        assert!(write_guard(&shared,&room,"red","人气红包",end,false,&red).is_ok());
        shared.lock().unwrap().ignore_fans_club=true;
        assert!(write_guard(&shared,&room,"red","人气红包",end,false,&red).is_err());
        assert!(write_guard(&shared,&room,"anchor","礼物",end,false,&anchor).is_ok());
    }
    #[test]fn condition_filters_keep_fans_club_distinct(){
        let cfg=Config{ignore_follow:true,ignore_medal:true,ignore_guard:true,ignore_level:true,..Default::default()};
        for requirement in [1,2,3,5]{assert!(requirement_block(&cfg,"anchor",&json!({"require_type":requirement})).is_some());}
        assert!(requirement_block(&cfg,"anchor",&json!({"require_type":4})).is_none());
        assert!(requirement_block(&cfg,"red",&json!({"receive_type":0,"rp_type":3,"join_requirement":2,"_fans":true})).is_none());
        assert!(requirement_block(&cfg,"red",&json!({"receive_type":0,"rp_type":0,"join_requirement":1})).is_some());
    }
    #[test]fn stale_socket_events_cannot_mark_a_replacement(){
        let mut active=HashMap::from([(12,(2,()))]);assert!(!socket_current(&active,12,1));assert!(socket_current(&active,12,2));active.remove(&12);assert!(!socket_current(&active,12,2));
    }
    #[test]fn polling_uses_the_correct_live_state(){let cfg=Config{poll_seconds:15,offline_poll_seconds:90,..Default::default()};assert_eq!(poll_interval(&cfg,1),15);assert_eq!(poll_interval(&cfg,0),90);}
    #[test]fn conflicting_lottery_ids_are_rejected(){assert!(lottery_id("red",&json!({"lot_id":10,"lottery_id":20})).is_err());assert_eq!(lottery_id("red",&json!({"lottery_id":"10"})).unwrap(),10);}
    #[test]fn monitor_records_do_not_block_later_participation(){for status in ["found","skipped","ended"]{assert!(!submitted(status));}for status in ["uncertain","joined","win","lose","result_unknown"]{assert!(submitted(status));}}
    #[test]fn submitted_matches_shared_statuses_for_every_state(){
        for status in ["found","skipped","ended","uncertain","rejected","joined","win","lose","result_unknown","other",""] {
            assert_eq!(submitted(status),SUBMITTED_STATUSES.contains(&status),"status {status:?}");
        }
    }
}
