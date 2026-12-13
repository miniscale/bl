//! 房间监控、抽奖发现、参与写入及结果补查的后台调度。
//!
//! 房间状态、抽奖轮询、弹幕连接准备分别限流并发；参与处理串行拥有账本。
//! 房间代次隔离删除后重加的旧任务，连接代次隔离重连后的旧事件。
//! 暂停可取消只读任务，但已经开始提交的参与请求要收完响应并保存结果。
use crate::{api::{Api,LIVE,MAIN,num,text},ledger::{Ledger,Record},model::{Config,RoomSnapshot,Shared,now},policy};
use crate::logging::LogEvent;
use crate::lottery_result::{self, Change};
use anyhow::{ensure,Context,Result};
use serde_json::{Value,json};
use std::{collections::{HashMap,HashSet},sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}},time::Duration};
use tokio::{sync::mpsc,task::JoinSet};
#[path = "room_socket.rs"]
mod room_socket;
#[path="award_history.rs"]
mod award_history;
#[path="lottery_timing.rs"]
mod timing;
use room_socket::{SocketEvent, SocketRetry};

/// 廉价克隆的配置快照：Arc 共享不可变配置，只在发布配置时创建新版本。
#[derive(Clone)]
struct RuntimeState {config:Arc<Config>,room_generations:Arc<HashMap<u64,u64>>,next_generation:u64,revision:u64}
impl RuntimeState {
    fn new(config:Config)->Self {
        let mut state=Self{config:Arc::new(config),room_generations:Arc::new(HashMap::new()),next_generation:0,revision:0};
        state.update_generations();state
    }
    // 存活房间保留代次，新增房间分配新代次；移除后重加不能复用旧请求身份。
    fn update_generations(&mut self) {
        let sources=self.config.rooms.iter().copied().collect::<HashSet<_>>();
        let generations=Arc::make_mut(&mut self.room_generations);
        generations.retain(|source,_|sources.contains(source));
        for source in &self.config.rooms {
            if !generations.contains_key(source) {self.next_generation+=1;generations.insert(*source,self.next_generation);}
        }
    }
}
impl std::ops::Deref for RuntimeState {type Target=Config;fn deref(&self)->&Config {&self.config}}
#[cfg(test)]
impl std::ops::DerefMut for RuntimeState {fn deref_mut(&mut self)->&mut Config {Arc::make_mut(&mut self.config)}}
type RuntimeConfig = Arc<Mutex<RuntimeState>>;
fn runtime_config(config:Config)->RuntimeConfig {Arc::new(Mutex::new(RuntimeState::new(config)))}
/// UI 持有的监控句柄。stop 只请求停止，finished 用于界面异步等待，Drop 最终回收线程。
pub struct Runner {stop:Arc<AtomicBool>,thread:Option<std::thread::JoinHandle<()>>,config:RuntimeConfig,view:Shared,api:Api,manual:mpsc::Sender<ManualJoin>}
struct ManualJoin {key:ResultKey, source:u64, generation:u64, end:u64}
impl Runner {
    pub fn start(mut config:Config,api:Api,view:Shared,recovered:Option<Ledger>)->Result<Self>{
        // 先恢复并归档账本，再启动网络工作；历史损坏时拒绝监控，避免失去防重依据。
        config.validate()?;
        let config=runtime_config(config);
        let initial=config.lock().unwrap().config.clone();
        view.lock().unwrap().configure_logs(initial.clone());
        let runtime_config=config.clone();let runtime_view=view.clone();
        let stop=Arc::new(AtomicBool::new(false));
        let api=api.with_stop(stop.clone())?.with_logs(view.clone());
        api.set_request_gap_ms(config.lock().unwrap().request_gap_ms);
        let runner_api=api.clone();
        let (manual,requests)=mpsc::channel(8);
        let flag=stop.clone();
        let thread=std::thread::Builder::new().name("bili-monitor".into()).spawn(move||{
            let result=(|| -> Result<()> {
                let mut ledger=Ledger::prepare(&crate::store::dir(),&initial,recovered,true).context("参与记录校验失败，已阻止启动监控")?;
                ledger.attach_view(runtime_view.clone());
                if flag.load(Ordering::Relaxed) {return Ok(());}
                event_log(&runtime_view,LogEvent::Monitor,"账本已确认，正在验证账号并连接房间");
                run_background(run(runtime_config.clone(),api,ledger,flag.clone(),runtime_view.clone(),requests))
            })();
            let final_config=runtime_config.lock().unwrap().clone();let stop_requested=flag.load(Ordering::Relaxed);
            let mut v=runtime_view.lock().unwrap();v.running=false;v.revision+=1;
            if let Err(e)=result{v.log(format!("已停止：{e:#}"));if !stop_requested {crate::notification::enqueue(&mut v,&final_config,crate::notification::Kind::Stopped,"监控异常停止","请打开助手查看运行日志并检查账号或网络");}}else{v.event(LogEvent::Monitor,"监控已停止");}
        }).context("创建监控线程失败")?;
        Ok(Self{stop,thread:Some(thread),config,view,api:runner_api,manual})
    }
    pub fn join_once(&self,row:&Record)->Result<()> {
        ensure!(!self.stop.load(Ordering::Relaxed)&&row.end>now()&&matches!(row.status.as_str(),"found"|"skipped"),"活动已结束或不可重复参与");
        let cfg=self.config.lock().unwrap().clone();
        let view=self.view.lock().unwrap();
        ensure!(view.running,"请先启动监控并等待账号验证");
        let source=view.rooms.iter().find(|r|r.id==row.room&&r.live.is_some()&&cfg.room_generations.contains_key(&r.source)).context("请先监控这个房间并等待状态确认")?.source;
        self.manual.try_send(ManualJoin{key:result_key(row),source,generation:cfg.room_generations[&source],end:row.end}).map_err(|_|anyhow::anyhow!("参与队列已满或监控已停止"))
    }
    /// 先验证并发布配置，再更新共享限速和日志上限；无需重启现有监控线程。
    pub fn update_config(&self,config:Config)->Result<()> {
        publish_config(&self.config,config)?;
        let current=self.config.lock().unwrap().config.clone();
        self.api.set_request_gap_ms(current.request_gap_ms);
        self.view.lock().unwrap().configure_logs(current);
        Ok(())
    }
    pub fn stop(&self){self.stop.store(true,Ordering::Relaxed);}
    pub fn finished(&self)->bool{self.thread.as_ref().is_none_or(|t|t.is_finished())}
}
impl Drop for Runner {fn drop(&mut self){self.stop();if let Some(t)=self.thread.take(){let _=t.join();}}}
fn run_background(future:impl std::future::Future<Output=Result<()>>)->Result<()> {
    let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(4).enable_all().build()?;
    let result=rt.block_on(future);
    // 业务 Future 已结束，包含已发送 POST 的响应处理及账本提交。
    // 取消后的 DNS 查询仍可能阻塞系统线程；限制运行时清理等待，避免界面一直停在退出中。
    // 该超时不强制终止已启动的系统阻塞操作，也不缩短前面的业务完成等待。
    rt.shutdown_timeout(Duration::from_secs(1));
    result
}
fn log(view:&Shared,s:impl AsRef<str>){view.lock().unwrap().log(s);}
fn event_log(view:&Shared,event:LogEvent,message:impl AsRef<str>) {
    view.lock().unwrap().event(event,message);
}
fn changed_skip(previous:Option<&Record>,row:&Record)->bool {
    previous.is_none_or(|old|old.status!=row.status||old.detail!=row.detail)
}
fn skip_row(ledger:&mut Ledger,view:&Shared,row:Record,previous:Option<&Record>,reason:impl ToString)->Result<()> {
    let detail=reason.to_string();let event=if local_skip(&detail){LogEvent::Skipped}else{LogEvent::Always};
    skip_row_event(ledger,view,row,previous,detail,event)
}
fn policy_event(reason:policy::Rejection)->LogEvent {if reason.is_condition(){LogEvent::Skipped}else{LogEvent::Always}}
fn skip_row_event(ledger:&mut Ledger,view:&Shared,mut row:Record,previous:Option<&Record>,detail:String,event:LogEvent)->Result<()> {
    row.status="skipped".into();row.detail=detail;
    if changed_skip(previous,&row) {event_log(view,event,format!("跳过 {}：{}",row.id,row.detail));}
    ledger.put(row)
}
// 只有明确的普通条件或本地取消原因可隐藏；网络、签名及安全数据异常始终可见。
fn local_skip(reason:&str)->bool {
    reason=="房间已移除，取消未发送请求"||["仅监控，自动参与未开启","已结束或结束时间未知","剩余时间低于参与门槛","奖品名称命中排除关键词","奖品名称未命中仅参与关键词","已过滤需要关注的抽奖","已过滤需要粉丝勋章的抽奖","已过滤需要大航海的抽奖","已过滤需要主站等级的抽奖","已过滤需要粉丝团的红包","自动关注已关闭，取消未发送请求","监控已暂停","监控已暂停，取消未发送的请求","抽奖已结束，取消请求"].contains(&reason)
}
// 调度只接纳两种已知类别。用值类型键避免在稳定轮询中为每条记录构造字符串。
type ResultKey = (u64, u64, bool, u64);
fn result_key(row:&Record)->ResultKey {(row.uid,row.room,row.kind=="red",row.id)}

/// 下标只在同一版账本快照内有效。开奖、重启和历史裁剪后重新建立待查索引。
#[derive(Default)]
struct ResultSchedule {
    due:HashMap<ResultKey,u64>,last:HashMap<ResultKey,u64>,settings:Option<(bool,u64,bool)>,
    attempts:HashMap<ResultKey,usize>,replaced:HashSet<ResultKey>,
    indexed:Option<(u64,u64)>,pending:Vec<usize>,
}
impl ResultSchedule {
    fn update(&mut self,cfg:&Config) {
        let settings=(cfg.result_check_enabled,cfg.result_check_seconds,cfg.result_backoff);
        if self.settings!=Some(settings) {
            if self.settings.is_some_and(|(enabled,_,backoff)|(!enabled&&settings.0)||backoff!=settings.2) {self.due.clear();self.attempts.clear();}
            else if !cfg.result_backoff {for (key,due) in &mut self.due {if let Some(last)=self.last.get(key){*due=last.saturating_add(settings.1);}}}
            self.settings=Some(settings);
        }
    }
    fn ready(&self,cfg:&Config,row:&Record,time:u64)->bool {
        cfg.result_check_enabled&&row.end>0&&row.end<=time&&row.awaiting_result()&&!row.result_expired(time)&&!self.replaced.contains(&result_key(row))&&!self.due.get(&result_key(row)).is_some_and(|due|*due>time)
    }
    fn started(&mut self,row:&Record,time:u64,seconds:u64){
        let key=result_key(row);
        let delay=if self.settings.is_some_and(|s|s.2) {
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
        self.pending.iter().map(|&i|&rows[i]).filter(|row|self.ready(cfg,row,time))
            .min_by_key(|r|(self.last.get(&result_key(r)).copied().unwrap_or(0),r.end,r.id)).cloned()
    }
}
fn publish_config(shared:&RuntimeConfig,mut config:Config)->Result<()> {
    config.validate()?;
    let mut current=shared.lock().unwrap();
    // 发布时就使已移除房间的旧身份失效；即便下次监控轮询前重加，也不会重新接纳旧任务。
    current.config=Arc::new(config);current.update_generations();current.revision+=1;Ok(())
}
/// 通用过滤顺序固定为自动参与开关、开奖时间、剩余门槛、排除词、仅参与词。
fn participation_block(cfg:&Config,kind:&str,title:&str,end:u64,time:u64)->Option<&'static str> {
    if !(if kind=="anchor"{cfg.auto_anchor}else{cfg.auto_red}) {return Some(crate::ledger::MONITOR_ONLY);}
    filter_block(cfg,title,end,time)
}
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
fn room_current(cfg:&RuntimeState,room:&Room)->bool {
    cfg.room_generations.get(&room.source)==Some(&room.generation)
}
/// 读取当前配置，不使用发现时的旧快照；关注与参与请求都必须通过发送前复核。
fn write_guard(config:&RuntimeConfig,room:&Room,kind:&str,title:&str,end:u64,follow:bool,v:&Value)->Result<()> {
    let cfg=config.lock().unwrap();
    ensure!(room_current(&cfg,room),"房间已移除，取消未发送请求");
    let block=if room.manual {filter_block(&cfg,title,end,now())}else{participation_block(&cfg,kind,title,end,now())};
    if let Some(reason)=block.or_else(||requirement_block(&cfg,kind,v)) {anyhow::bail!("{reason}");}
    ensure!(!follow||cfg.auto_follow,"自动关注已关闭，取消未发送请求");Ok(())
}
fn guarded_api(api:&Api,config:&RuntimeConfig,room:&Room,kind:&str,title:&str,end:u64,follow:bool,v:&Value)->Api {
    let config=config.clone();let room=room.clone();let kind=kind.to_string();let title=title.to_string();let v=v.clone();
    api.with_write_guard(Arc::new(move||write_guard(&config,&room,&kind,&title,end,follow,&v)))
}
/// 业务拒绝和连接中断分开显示，两者都不自动重提。
fn finish_join(row:&mut Record,result:Result<Value>,write_started:bool) {
    match result {
        Ok(_)=>{row.status="joined".into();row.detail="接口已接受参与".into();},
        Err(e) if e.is::<crate::api::JoinRejected>()=>{row.status="rejected".into();row.detail=e.to_string();},
        Err(e)=>{row.status=if write_started {"uncertain"} else {"skipped"}.into();row.detail=e.to_string();}
    }
}
fn socket_current<T>(active:&HashMap<u64,(u64,T)>,room:u64,generation:u64)->bool {
    active.get(&room).is_some_and(|(current,_)|*current==generation)
}
fn poll_interval(cfg:&Config,live:u64)->u64 {if live==1 {cfg.poll_seconds}else{cfg.offline_poll_seconds}}
// 状态、轮询与连接准备使用独立并发额度，最终 HTTP 请求仍共享账号级限速。
const ROOM_BATCH_SIZE:usize=50;
const ROOM_STATUS_WORKERS:usize=2;
const ROOM_POLL_WORKERS:usize=4;
const SOCKET_CONNECT_WORKERS:usize=4;
/// source 为配置号，id 为规范号；多个短号别名可共享同一个规范房间的轮询和连接。
/// next、status_next 为抽奖和状态查询的 Unix 秒。连接重试按规范房间号单独计时。
#[derive(Clone,Debug)]
struct Room {source:u64,generation:u64,id:u64,anchor:u64,name:String,title:String,live:u64,next:u64,red_next:u64,connected:bool,checked:bool,status_next:u64,urgent:bool,manual:bool,idle:bool,last_red:u64}
impl Room {
    fn new(source:u64)->Self {Self{source,generation:0,id:source,anchor:0,name:String::new(),title:String::new(),live:0,next:0,red_next:u64::MAX,connected:false,checked:false,status_next:0,urgent:false,manual:false,idle:false,last_red:0}}
    fn wants_socket(&self)->bool {self.checked&&self.live==1&&!self.idle}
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
struct RoomInfo {id:u64,anchor:u64,name:String,title:Option<String>,live:u64}
/// 规范房间号、主播身份和直播状态必须同时有效，不能把未知状态当作未开播。
fn room_info(value:&Value)->Result<RoomInfo> {
    let id=num(&value["room_id"]);let anchor=num(&value["uid"]);
    let live=value["live_status"].as_u64().or_else(||value["live_status"].as_str().and_then(|v|v.parse().ok()));
    ensure!(id>0&&anchor>0&&live.is_some_and(|v|v<=2),"房间身份或直播状态未知");
    Ok(RoomInfo{id,anchor,name:text(&value["uname"]).chars().take(200).collect(),title:value["title"].as_str().map(|title|title.chars().take(500).collect()),live:live.unwrap()})
}
/// 兼容按短号或规范号索引的批量响应，取出条目后仍验证它确实属于请求房间。
fn batch_room_info(value:&Value,room:&Room)->Result<RoomInfo> {
    let rows=value["by_room_ids"].as_object().context("批量房间响应结构未知")?;
    let row=rows.get(&room.source.to_string()).or_else(||rows.get(&room.id.to_string()))
        .or_else(||rows.values().find(|v|num(&v["short_id"])==room.source)).context("批量响应缺少房间")?;
    let info=room_info(row)?;
    ensure!(info.id==room.source||info.id==room.id||num(&row["short_id"])==room.source,"批量响应房间不匹配");
    Ok(info)
}
fn went_live(room:&Room,info:&RoomInfo)->bool {
    room.checked&&room.id==info.id&&room.anchor==info.anchor&&room.live!=1&&info.live==1
}
fn apply_room_info(room:&mut Room,info:RoomInfo,cfg:&Config,time:u64) {
    if !room.checked||room.id!=info.id||room.live!=info.live||room.anchor!=info.anchor {
        room.idle=false;room.last_red=time;
        room.next=0;
        room.red_next=if info.live==1||cfg.offline_red {0}else{u64::MAX};
    }
    room.id=info.id;room.anchor=info.anchor;room.live=info.live;room.checked=true;
    if !info.name.is_empty(){room.name=info.name;}
    if let Some(title)=info.title {room.title=title;}
    room.status_next=time.saturating_add(if room.idle {cfg.idle_poll_seconds}else{poll_interval(cfg,room.live)});
}
fn next_poll(rooms:&[Room],busy:&HashSet<u64>,time:u64)->Option<usize> {
    rooms.iter().enumerate().filter(|(_,r)|r.checked&&r.due()<=time&&!busy.contains(&r.id))
        .min_by_key(|(_,r)|(!r.urgent,r.due(),r.live!=1,r.source)).map(|(i,_)|i)
}
fn poll_started(rooms:&mut [Room],id:u64) {
    // 一次弹幕提示属于规范房间，同时消费所有短号别名的提示，避免重复轮询。
    for room in rooms.iter_mut().filter(|r|r.id==id) {room.urgent=false;}
}
fn next_status(rooms:&[Room],busy:&HashSet<u64>,fallback:&HashSet<u64>,time:u64)->Option<(Vec<u64>,bool)> {
    let mut due:Vec<_>=rooms.iter().filter(|r|r.status_next<=time&&!busy.contains(&r.source)).collect();
    due.sort_unstable_by_key(|r|(r.status_next,r.source));
    let first=*due.first()?;
    // 最早到期的房间决定本轮路径，避免单房间回退任务长期被批量任务挤占。
    if fallback.contains(&first.source) {return Some((vec![first.source],false));}
    Some((due.into_iter().filter(|r|!fallback.contains(&r.source)).take(ROOM_BATCH_SIZE).map(|r|r.source).collect(),true))
}
/// 在发现时将相对时间换成绝对时间，防止队列等待无意中延长抽奖有效期。
fn freeze_lottery_time(value:&mut Value,time:u64) {
    let end=policy::end_at_at(value,time);
    let published=timing::published_at(value,time);
    if let Some(object)=value.as_object_mut() {
        for key in ["current_time","current_timestamp","currentTime","time","start_time","last_time","startTime","lastTime","endTime"] {object.remove(key);}
        object.insert("end_time".into(),json!(end));
        object.insert("_published".into(),json!(published));
    }
}
/// 发现消息保留来源代次；结果消息按已有账本身份处理，删除监控房间不删除历史结果。
enum Work {Lottery{room:Room,kind:&'static str,value:Value},Hint{room:Room,kind:&'static str,value:Value},Result{room:u64,kind:String,value:Value}}
// 保留待发送结果及排队位置。停止时不再等待容量，接收方会排空已接收的消息。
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
fn refresh_rooms(view:&Shared,rooms:&[Room]) {
    let mut v=view.lock().unwrap();
    let unchanged=v.rooms.len()==rooms.len()&&v.rooms.iter().zip(rooms).all(|(old,room)|
        old.source==room.source&&old.id==room.id&&old.name==room.name&&old.title==room.title&&old.live==room.checked.then_some(room.live)&&old.connected==room.connected);
    if unchanged {return;}
    v.rooms=rooms.iter().map(|room|RoomSnapshot{source:room.source,id:room.id,name:room.name.clone(),title:room.title.clone(),live:room.checked.then_some(room.live),connected:room.connected}).collect();
    v.revision+=1;
}
async fn run(config:RuntimeConfig,api:Api,ledger:Ledger,stop:Arc<AtomicBool>,view:Shared,manual:mpsc::Receiver<ManualJoin>)->Result<()> {
    let nav=api.nav().await?;let uid=num(&nav["mid"]);
    ensure!(uid>0&&nav["isLogin"]==true,"登录失效，请保存有效Cookie");
    api.check_uid(uid)?;
    {let mut v=view.lock().unwrap();v.account=text(&nav["uname"]).to_owned();v.running=true;v.revision+=1;}
    event_log(&view,LogEvent::Monitor,"账号已确认，启动房间监控");
    let (work_tx,work_rx)=mpsc::channel(64);
    let (result_tx,result_rx)=mpsc::channel(64);
    let worker_done=Arc::new(AtomicBool::new(false));
    let monitor=monitor_rooms(&config,&api,uid,&stop,&view,work_tx,result_tx);
    let worker=process_work(&config,&api,uid,ledger,&stop,&worker_done,&view,work_rx,result_rx,manual);
    tokio::pin!(monitor,worker);
    // 只读监控先失败时仍等待参与处理结束，不能丢弃已经开始提交的 POST 及其账本更新。
    tokio::select! {
        result=&mut monitor=>{worker_done.store(true,Ordering::Relaxed);let completion=worker.await;result?;completion?;},
        result=&mut worker=>{result?;monitor.await?;},
    }
    Ok(())
}
/// 单一消费者拥有账本并串行参与；结果队列优先，过期扫描与发现处理共用此消费循环。
async fn process_work(config:&RuntimeConfig,api:&Api,uid:u64,mut ledger:Ledger,stop:&Arc<AtomicBool>,done:&Arc<AtomicBool>,view:&Shared,mut work:mpsc::Receiver<Work>,mut results:mpsc::Receiver<Work>,mut manual:mpsc::Receiver<ManualJoin>)->Result<()> {
    let mut last_expiry_scan=None;
    let mut maintenance=now()+3600;
    let mut rooms_due=0;
    let mut cached_rooms=Vec::new();
    let mut waiting=timing::Waiting::default();
    let mut tick=tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while !stop.load(Ordering::Relaxed)&&!done.load(Ordering::Relaxed) {
        if work.is_closed()&&results.is_closed(){break;}
        tokio::select! {
            biased;
            Some(event)=results.recv()=>if let Work::Result{room,kind,value}=event {apply_result(&mut ledger,uid,room,&kind,&value,view,config)?;},
            _=tick.tick()=>{
                let time=now();if last_expiry_scan!=Some(time) {ledger.expire_results(time)?;last_expiry_scan=Some(time);}
                if time>=maintenance {
                    let current=config.lock().unwrap().config.clone();
                    ledger.maintain(current.history_retention_days,current.db_log_retention_days)?;
                    maintenance=time+3600;
                }
                if time>=rooms_due {
                    rooms_due=time+30;
                    let rooms=view.lock().unwrap().rooms.clone();
                    if rooms!=cached_rooms {
                        match ledger.save_rooms(&rooms) {
                            Ok(())=>cached_rooms=rooms,
                            Err(e)=>log(view,format!("保存房间资料失败：{e:#}")),
                        }
                    }
                }
                let due=waiting.pop(&config.lock().unwrap(),time);
                if let Some(request)=due {
                    let id=request.key.3;
                    if let Err(e)=refresh_join(request,false,api,config,uid,&mut ledger,view,stop).await {log(view,format!("定时参与 {id} 已取消，{e}"));}
                }
            },
            Some(request)=manual.recv()=>{
                let id=request.key.3;
                waiting.cancel(request.key);
                if let Err(e)=refresh_join(request,true,api,config,uid,&mut ledger,view,stop).await {log(view,format!("手动参与 {id} 已取消，{e}"));}
            },
            Some(event)=work.recv()=>match event {
                Work::Lottery{room,kind,value}=>{
                    if waiting.defer(config,uid,&room,kind,&value,&mut ledger,view)? {continue;}
                    if let Err(e)=handle_lottery(api,config,uid,&room,kind,value,&mut ledger,view,stop).await {log(view,format!("房间 {} 抽奖处理：{e:#}",room.id));}
                },
                Work::Hint{room,kind,value}=>if room_current(&config.lock().unwrap(),&room) {
                    if let Ok(Some(id))=result_identity(kind,room.id,&value) {
                        if ledger.lookup(uid,room.id,kind,id)?.is_none() {
                            let title=if kind=="anchor"{text(&value["award_name"])}else{"人气红包"};
                            let row=Record{uid,room:room.id,kind:kind.into(),id,title:title.chars().take(300).collect(),status:"found".into(),detail:"弹幕发现，等待接口核实".into(),end:policy::end_at(&value),updated:now(),info:crate::lottery_info::LotteryInfo::capture(kind,&room.name,&value)};
                            ledger.put(row.clone())?;notify_discovery(&row,config,view);
                        }
                    }
                },
                Work::Result{..}=>unreachable!(),
            },
        }
    }
    // 只收尾结果，不再处理发现或触发参与。关闭后最多处理一个队列，逐条检查时间预算。
    results.close();
    let started=std::time::Instant::now();
    let mut drained=0;
    while started.elapsed()<Duration::from_secs(2) {
        let Ok(Work::Result{room,kind,value})=results.try_recv() else {break;};
        apply_result(&mut ledger,uid,room,&kind,&value,view,config)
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
    let (tx,mut rx)=mpsc::channel::<(u64,u64,SocketEvent)>(64);
    let mut retries=HashMap::<u64,SocketRetry>::new();
    let initial=config.lock().unwrap().clone();
    let mut sockets=JoinSet::new();
    let mut active=HashMap::<u64,(u64,tokio::task::AbortHandle)>::new();let mut generation=0u64;
    let mut rooms=Vec::new();sync_rooms(&mut rooms,&initial);
    let mut rooms_revision=initial.revision;
    let mut statuses=JoinSet::<(u64,Vec<(u64,u64)>,bool,Result<Value>)>::new();let mut fallback=HashSet::new();
    let mut status_tasks=HashMap::<u64,(Vec<(u64,u64)>,tokio::task::AbortHandle)>::new();
    let mut polls=JoinSet::<(u64,Room,PollOutcome)>::new();
    let mut idle_scan=None;
    let mut poll_tasks=HashMap::<u64,(Room,tokio::task::AbortHandle)>::new();let mut result_jobs=JoinSet::<(Record,Result<Value>)>::new();let mut task_generation=0u64;
    let mut intervals=timing::intervals(&initial);
    let mut result_schedule=ResultSchedule::default();let mut last_result_scan=None;
    let mut history=JoinSet::<Result<()>>::new();let mut next_history=0;
    let mut tick=tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    refresh_rooms(view,&rooms);
    while !stop.load(Ordering::Relaxed){
        tick.tick().await;
        let cfg=config.lock().unwrap().clone();
        if rooms_revision!=cfg.revision {
            sync_room_config(&mut rooms,&cfg,&mut fallback,&mut active);rooms_revision=cfg.revision;
            retries.retain(|id,_|rooms.iter().any(|r|r.checked&&r.live==1&&r.id==*id));
        }
        // 过期的只读任务可取消；已发送的参与写入在 process_work 中运行，不在这里中止。
        status_tasks.retain(|_,(keys,handle)|{let keep=keys.iter().any(|(source,generation)|cfg.room_generations.get(source)==Some(generation));if !keep{handle.abort();}keep});
        poll_tasks.retain(|_,(old,handle)|{let keep=rooms.iter().any(|room|room.key()==old.key()&&room.id==old.id);if !keep{handle.abort();}keep});
        result_schedule.update(&cfg);
        if intervals!=timing::intervals(&cfg) {
            for r in rooms.iter_mut().filter(|r|r.checked) {
                if r.idle {r.idle=false;r.next=0;r.red_next=0;r.status_next=0;continue;}
                r.status_next=now()+poll_interval(&cfg,r.live);
                if !r.urgent {r.next=now()+cfg.poll_seconds;}
                r.red_next=if r.live!=1&&!cfg.offline_red {u64::MAX}else{0};
            }
            intervals=timing::intervals(&cfg);idle_scan=None;
        }
        while let Some(done)=statuses.try_join_next() {
            match done {
                Ok((token,keys,batch,response))=>{
                    if status_tasks.remove(&token).is_none(){continue;}
                    if batch&&response.is_err() {
                        let mut current=false;
                        for room in rooms.iter_mut().filter(|room|keys.contains(&room.key())) {if room_current(&config.lock().unwrap(),room){room.status_next=now()+30;current=true;}}
                        if current {log(view,format!("批量房间状态查询失败，{}后重试：{:#}",crate::duration_format::format_seconds(30),response.unwrap_err()));}
                        continue;
                    }
                    for (source,generation) in keys {
                        let Some(room)=rooms.iter_mut().find(|r|r.key()==(source,generation))else{continue;};
                        if !room_current(&config.lock().unwrap(),room){continue;}
                        let info=match &response {Ok(v)=>if batch {batch_room_info(v,room)}else{room_info(v)},Err(e)=>Err(anyhow::anyhow!("{e:#}"))};
                        match info {
                            Ok(info)=>{
                                let changed=!room.checked||room.live!=info.live||room.id!=info.id;
                                let went_live=went_live(room,&info);
                                apply_room_info(room,info,&cfg,now());fallback.remove(&source);
                                if went_live&&cfg.live_notice_rooms.contains(&source) {
                                    crate::notification::enqueue(&mut view.lock().unwrap(),&cfg,crate::notification::Kind::Live { source, room: room.id },"关注的直播间开播了",format!("{} · 房间 {} · {}",room.name,room.id,room.title));
                                }
                                if changed {
                                    let status=match room.live {1=>"直播中",2=>"轮播中",_=>"未开播"};
                                    event_log(view,LogEvent::RoomStatus,format!("房间 {} · {status}",room.id));
                                }
                            },
                            Err(e) if batch=>{fallback.insert(source);room.status_next=0;log(view,format!("房间 {source} 批量状态查询失败，改用单房间查询：{e}"));},
                            Err(e)=>{room.status_next=now()+30;log(view,format!("房间 {source} 状态查询：{e}"));},
                        }
                    }
                },
                Err(e) if e.is_cancelled()=>{},
                Err(e)=>return Err(e).context("房间状态任务异常"),
            }
        }
        while let Some(done)=polls.try_join_next() {
            match done {
                Ok((token,old,result))=>{
                    if poll_tasks.remove(&token).is_none()||!room_current(&config.lock().unwrap(),&old)||!rooms.iter().any(|room|room.key()==old.key()&&room.id==old.id){continue;}
                    let id=old.id;
                    let time=now();
                    for room in rooms.iter_mut().filter(|r|r.id==id&&r.live==old.live&&r.anchor==old.anchor) {
                        result.schedule(room,&cfg,time);
                    }
                    if !stop.load(Ordering::Relaxed) {
                        for (name,outcome) in [("天选",result.anchor),("红包",result.red)] {
                            if let Some(Err(e))=outcome {log(view,format!("房间 {id} {name}查询：{e:#}"));}
                        }
                    }
                },
                Err(e) if e.is_cancelled()=>{},
                Err(e)=>return Err(e).context("房间轮询任务异常"),
            }
        }
        // 天选的房间查询可能已变成下一场，必须核对原抽奖 ID；红包兼容缺省 ID 的结果。
        while let Some(done)=result_jobs.try_join_next() {
            match done {
                Ok((row,response))=>match response {
                    Ok(mut value)=>{
                        if row.kind=="anchor"&&matches!(result_identity("anchor",row.room,&value),Ok(Some(id)) if id!=row.id) {
                            result_schedule.replaced.insert(result_key(&row));
                            event_log(view,LogEvent::Ended,format!("天选 {} 已换场，等待中奖历史或推送核对",row.id));continue;
                        }
                        if let Err(e)=bind_result(&row,&mut value) {log(view,format!("开奖查询 {}：{e}，已忽略",row.id));continue;}
                        if !send_result(&results,Work::Result{room:row.room,kind:row.kind,value},stop).await? {
                            log(view,"监控已停止，1 条未入队开奖结果待补查");return Ok(());
                        }
                    },
                    Err(e)=>if !stop.load(Ordering::Relaxed){log(view,format!("开奖查询 {}：{e}",row.id));},
                },
                Err(e)=>return Err(e).context("开奖查询任务异常"),
            }
        }
        if active.len()>cfg.websocket_limit {
            let mut ids=active.keys().copied().collect::<Vec<_>>();ids.sort_unstable();
            for id in ids.into_iter().skip(cfg.websocket_limit) {
                if let Some((_,handle))=active.remove(&id) {handle.abort();}
                for r in rooms.iter_mut().filter(|r|r.id==id) {r.connected=false;}
            }
        }
        // 正常结束与错误都排在该连接的最后一条业务消息之后，不能因任务先结束就丢弃队列尾部。
        while let Ok((room,token,event))=rx.try_recv(){
            if !socket_current(&active,room,token)||!rooms.iter().any(|r|r.id==room&&room_current(&config.lock().unwrap(),r)) {continue;}
            let mut msg=match event {
                SocketEvent::Open=>{
                    for r in rooms.iter_mut().filter(|r|r.id==room) {r.connected=true;}
                    event_log(view,LogEvent::Room,format!("房间 {room} 连接已建立"));
                    continue;
                }
                SocketEvent::Closed(retry,reason)=>{
                    active.remove(&room);
                    for r in rooms.iter_mut().filter(|r|r.id==room) {r.connected=false;}
                    if !stop.load(Ordering::Relaxed)&&rooms.iter().any(|r|r.id==room&&r.checked&&r.live==1) {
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
                if let Some(r)=rooms.iter().find(|r|r.id==room&&r.live==1) {
                    if let Some(hint)=socket_hint(r,cmd,&msg["data"]) {
                        if work.try_send(hint).is_err(){log(view,format!("房间 {room} 发现队列繁忙，改由轮询核实"));}
                    }
                }
                for r in rooms.iter_mut().filter(|r|r.id==room&&r.live==1){
                    if cmd.contains("RED_POCKET") {r.red_next=0;r.last_red=now();}else{r.next=0;}
                    r.urgent=true;
                }
            }
        }
        while let Some(result)=sockets.try_join_next(){
            // 只有任务异常退出才没有 Closed 事件。按任务 ID 回收，不能误关同一房间的新连接。
            if let Err(e)=result {
                if e.is_cancelled(){continue;}
                if let Some(id)=active.iter().find_map(|(&id,(_,h))|(h.id()==e.id()).then_some(id)) {
                    active.remove(&id);
                    for r in rooms.iter_mut().filter(|r|r.id==id) {r.connected=false;}
                    retries.insert(id,SocketRetry::default());
                    log(view,format!("房间 {id} 连接任务异常，{}后重试：{e}",crate::duration_format::format_seconds(30)));
                }
            }
        }
        let time=now();
        if cfg.idle_enabled&&idle_scan!=Some(time) {
            idle_scan=Some(time);
            let running=timing::running_rooms(&view.lock().unwrap().records,uid,time);
            for room in &mut rooms {
                if timing::update_idle(room,&cfg,time,running.contains(&room.id)) {
                    let label=if room.idle {"已闲置降频"}else{"已恢复正常检查"};
                    event_log(view,LogEvent::RoomStatus,format!("房间 {} · {label}",room.id));
                }
            }
        }
        prune_sockets(&mut active,&mut rooms);
        retries.retain(|id,_|rooms.iter().any(|r|r.wants_socket()&&r.id==*id));
        // 认证后才识别出的别名共享已有规范房间连接的状态。
        let connected=rooms.iter().filter(|room|room.connected&&active.contains_key(&room.id)).map(|room|room.id).collect::<HashSet<_>>();
        for room in &mut rooms {room.connected=connected.contains(&room.id);}
        // 连接准备独立于抽奖和结果查询，也不等待该房间下一次轮询时刻。
        let mut connecting=active.keys().filter(|id|!rooms.iter().any(|r|r.id==**id&&r.connected)).count();
        for room in &rooms {
            if active.len()>=cfg.websocket_limit||connecting>=SOCKET_CONNECT_WORKERS {break;}
            if room.wants_socket()&&!active.contains_key(&room.id)&&retries.get(&room.id).is_none_or(SocketRetry::ready)&&room_current(&config.lock().unwrap(),room) {
                let id=room.id;generation+=1;let token=generation;
                let handle=sockets.spawn(room_socket::run(api.clone(),uid,id,token,tx.clone(),retries.remove(&id)));
                active.insert(id,(token,handle));connecting+=1;
            }
        }
        // 一批最多查询 50 间；只有条目缺失或无法解析的房间才回退到 room_init。
        // 整个批量请求失败时先延后重试，不立即放大为逐房间请求。
        let mut status_busy=status_tasks.values().flat_map(|(keys,_)|keys.iter().filter(|(source,generation)|cfg.room_generations.get(source)==Some(generation)).map(|key|key.0)).collect::<HashSet<_>>();
        while statuses.len()<ROOM_STATUS_WORKERS {
            if let Some((sources,batch))=next_status(&rooms,&status_busy,&fallback,now()) {
                status_busy.extend(sources.iter().copied());let a=api.clone();
                let keys=rooms.iter().filter(|room|sources.contains(&room.source)).map(Room::key).collect::<Vec<_>>();task_generation+=1;let token=task_generation;
                let job_keys=keys.clone();
                let handle=statuses.spawn(async move {let response=if batch {a.room_base_info(&sources).await}
                    else {a.get(LIVE,"/room/v1/Room/room_init",&[("id",sources[0].to_string())]).await};(token,job_keys,batch,response)});
                status_tasks.insert(token,(keys,handle));
            }else{break;}
        }
        let mut poll_busy=poll_tasks.values().map(|(room,_)|room.id).collect::<HashSet<_>>();
        while polls.len()<ROOM_POLL_WORKERS {
            let Some(index)=next_poll(&rooms,&poll_busy,now())else{break;};
            let mut room=rooms[index].clone();poll_started(&mut rooms,room.id);poll_busy.insert(room.id);
            // 仅快照中的到期时间归零，标记本次实际查询的类别，避免另一种计时器被重置。
            let time=now();if room.next<=time {room.next=0;}if room.red_next<=time {room.red_next=0;}
            let a=api.clone();let sender=work.clone();let current=config.clone();let job_room=room.clone();task_generation+=1;let token=task_generation;
            let handle=polls.spawn(async move {let result=poll_room(&a,&job_room,&sender,&current).await;(token,job_room,result)});
            poll_tasks.insert(token,(room,handle));
        }
        let time=now();
        while let Some(done)=history.try_join_next(){
            if let Err(e)=done.context("天选中奖记录查询任务异常")? {log(view,format!("天选中奖历史查询：{e}"));}
            next_history=time+300;
        }
        // 补查只同时执行一条，优先最久未查的记录；基于账本而非当前监控房间列表。
        if result_jobs.is_empty()&&last_result_scan!=Some(time) {
            last_result_scan=Some(time);
            let pending=result_schedule.next(&cfg,&view.lock().unwrap(),uid,time);
            if cfg.result_check_enabled&&history.is_empty()&&time>=next_history&&api.cooldown_seconds()==0 {
                let candidates=award_history::candidates(&view.lock().unwrap().records,&rooms,uid,time);
                if !candidates.is_empty() {
                    history.spawn(award_history::recover(api.clone().for_result_check(),uid,candidates,results.clone(),config.clone()));
                }else{next_history=time+5;}
            }
            if let Some(row)=pending {
                result_schedule.started(&row,time,cfg.result_check_seconds);let a=api.before(row.result_deadline()).for_result_check();
                result_jobs.spawn(async move {let response=if row.kind=="anchor" {a.anchor_check(row.room).await}
                    else{a.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetWinners",&[("lot_id",row.id.to_string()),("write_off_only","false".into())]).await};(row,response)});
            }
        }
        refresh_rooms(&view,&rooms);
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
        let permit=work.reserve().await.context("抽奖处理队列已关闭")?;
        if !room_current(&config.lock().unwrap(),room){return Ok(());}
        permit.send(Work::Lottery{room:room.clone(),kind,value});
    }
    Ok(())
}
/// 只读取房间响应顶层的本人资格。详情省略该字段时沿用同一轮列表的结果，
/// 明确的否定或无法识别的值都不能被列表中的肯定覆盖。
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
// None 未到期，Ok(false) 成功但为空，Ok(true) 发现活动。两类错误独立退避。
#[derive(Default)]
struct PollOutcome {anchor:Option<Result<bool>>,red:Option<Result<bool>>}
impl PollOutcome {
    fn schedule(&self,room:&mut Room,cfg:&Config,time:u64) {
        if matches!(self.red,Some(Ok(true))) {
            room.last_red=time;
            if room.idle {room.idle=false;room.status_next=0;}
        }
        if room.urgent {return;}
        let due=|interval:u64,failed:bool| {
            let interval=if room.idle {cfg.idle_poll_seconds} else {interval};
            time.saturating_add(interval.max(if failed {30}else{0}))
        };
        if let Some(outcome)=&self.anchor {room.next=due(cfg.poll_seconds,outcome.is_err());}
        if let Some(outcome)=&self.red {
            room.red_next=if room.live==1 {due(cfg.red_poll_seconds,outcome.is_err())}
                else if cfg.offline_red {due(cfg.offline_poll_seconds,outcome.is_err())}else{u64::MAX};
        }
    }
}
async fn poll_room(api:&Api,r:&Room,work:&mpsc::Sender<Work>,config:&RuntimeConfig)->PollOutcome {
    let mut result=PollOutcome::default();
    if !room_current(&config.lock().unwrap(),r){return result;}
    if r.live==1&&r.next==0 {
        result.anchor=Some(async {
            let value=api.anchor_check(r.id).await?;
            let found=num(&value["id"])>0;
            if found {queue_lotteries(r,"anchor",vec![value],work,config).await?;}
            Ok(found)
        }.await);
    }
    if r.red_next==0&&(r.live==1||config.lock().unwrap().offline_red)&&room_current(&config.lock().unwrap(),r) {
        result.red=Some(poll_red(api,r,work,config).await);
    }
    result
}
async fn poll_red(api:&Api,r:&Room,work:&mpsc::Sender<Work>,config:&RuntimeConfig)->Result<bool> {
    let red=api.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList",&[("room_id",r.id.to_string())]).await?;
    if !room_current(&config.lock().unwrap(),r){return Ok(false);}
    check_red_room(&red,r.id)?;
    let fans=viewer_fans(&red,None);
    let mut list=red_rows(&red)?.iter().take(100).cloned().collect::<Vec<_>>();
    for v in &mut list {
        ensure!(v.is_object(),"红包列表结构未知");
        v["_fans"]=json!(fans);
    }
    let found=!list.is_empty();
    queue_lotteries(r,"red",list,work,config).await?;
    Ok(found)
}
// 定时与手动任务都重新核实房间和活动。只有手动操作允许跳过自动参与开关。
async fn refresh_join(req:ManualJoin,manual:bool,api:&Api,cfg:&RuntimeConfig,uid:u64,ledger:&mut Ledger,view:&Shared,stop:&Arc<AtomicBool>)->Result<()> {
    let (owner,room_id,red,id)=req.key;
    ensure!(owner==uid,"记录不属于当前账号");
    let kind=if red {"red"}else{"anchor"};
    let row=ledger.lookup(uid,room_id,kind,id)?.context("活动记录已移除")?;
    ensure!(matches!(row.status.as_str(),"found"|"skipped")&&row.end==req.end&&row.end>now(),"活动已变化、已提交或已结束");
    let mut room=Room::new(req.source);room.generation=req.generation;
    {let current=cfg.lock().unwrap();
        ensure!(room_current(&current,&room),"房间已移除");
        ensure!(manual||timing::enabled(&current,red),"自动参与已关闭");
    }
    let api=api.before(req.end);
    let status=api.get(LIVE,"/room/v1/Room/room_init",&[("id",req.source.to_string())]).await?;
    let info=room_info(&status)?;
    ensure!(info.id==room_id,"房间身份已变化");
    ensure!(manual||info.live==1||(red&&cfg.lock().unwrap().offline_red),"房间已下播");
    room.name=row.info.host.clone();room.manual=manual;
    apply_room_info(&mut room,info,&cfg.lock().unwrap(),now());
    let value=if red {
        let list=api.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList",&[("room_id",room_id.to_string())]).await?;
        check_red_room(&list,room_id)?;
        let (mut item,fans)=red_detail(&list,id,None)?;item["_fans"]=json!(fans);item
    }else{api.anchor_check(room_id).await?};
    ensure!(result_identity(kind,room_id,&value)?==Some(id),"已换场或活动不存在");
    handle_lottery(&api,cfg,uid,&room,kind,value,ledger,view,stop).await
}
async fn handle_lottery(api:&Api,cfg:&RuntimeConfig,uid:u64,r:&Room,kind:&str,mut v:Value,ledger:&mut Ledger,view:&Shared,stop:&Arc<AtomicBool>)->Result<()> {
    // 先丢弃旧房间代次，再检查防重；已提交或结果未知的记录不因重新发现而再次参与。
    if !room_current(&cfg.lock().unwrap(),r){return Ok(());}
    let id=lottery_id(kind,&v)?;
    if id==0||stop.load(Ordering::Relaxed){return Ok(());}
    if kind=="red" {check_red_room(&v,r.id)?;}
    ensure!(result_identity(kind,r.id,&v)?==Some(id),"抽奖身份不匹配");
    if ledger.lookup(uid,r.id,kind,id)?.is_some_and(|row|submitted(&row.status)){
        // 已参与的红包即使还没有名单，列表也可能首次提供类型。
        if kind=="red"||lottery_result::has_winners(kind,&v)||server_joined(kind,&v) {apply_result(ledger,uid,r.id,kind,&v,view,cfg)?;}
        return Ok(());
    }
    let mut info=crate::lottery_info::LotteryInfo::capture(kind,&r.name,&v);
    let mut awards=if kind=="red" {crate::lottery_info::filter_awards(&v)} else {String::new()};
    let list_end=policy::end_at(&v);
    let ended=num(&v["lot_status"])==2 || (list_end>0 && list_end<=now());
    let mut detail_verified=false;
    if kind=="red"&&!ended&&num(&v["user_status"])!=1&&!lottery_result::has_winners(kind,&v)&&(r.manual||cfg.lock().unwrap().auto_red) {
        // 仅本人资格允许从本次列表补齐，费用和参与限制仍须查验对应红包的详情。
        let list_fans=v["_fans"].as_bool();
        let response=api.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketGetInfo",&[("room_id",r.id.to_string()),("lot_id",id.to_string())]).await;
        if !room_current(&cfg.lock().unwrap(),r){return Ok(());}
        if stop.load(Ordering::Relaxed){return Ok(());}
        if let Ok(detail)=&response {check_red_room(detail,r.id)?;}
        let (mut fresh,fans)=match response.and_then(|detail| red_detail(&detail,id,list_fans)) {
            Ok(data)=>data,
            Err(e)=>{
                let prior=ledger.lookup(uid,r.id,kind,id)?;
                if let Some(old)=&prior { info.fill_missing(&old.info); }
                let end=prior.as_ref().map(|o|o.end).filter(|t|*t>0).unwrap_or(list_end);
                let row=Record{uid,room:r.id,kind:kind.into(),id,title:"人气红包".into(),status:"found".into(),detail:String::new(),end,updated:now(),info};
                if prior.is_none(){notify_discovery(&row,cfg,view);}
                return skip_row(ledger,view,row,prior.as_ref(),format!("红包详情未确认，未提交，下次发现时复查：{e}"));
            }
        };
        if !has_time(&fresh)&&list_end>0 {fresh["end_time"]=json!(list_end);fresh["current_time"]=json!(0);fresh["current_timestamp"]=json!(0);}
        v=fresh;
        check_red_room(&v,r.id)?;
        ensure!(result_identity(kind,r.id,&v)?==Some(id),"红包详情身份不匹配");
        detail_verified=true;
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
    let previous=ledger.lookup(uid,r.id,kind,id)?;
    if let Some(previous)=&previous{row.info.fill_missing(&previous.info);}
    // 已知的开奖时间沿用原记录，不能通过后续响应将补查期限一再向后推迟。
    if list_end>0 {row.end=row.end.min(list_end);}
    if let Some(previous)=&previous{if previous.end>0&&(row.end>0||server_joined(kind,&v)){row.end=if row.end==0 {previous.end} else {row.end.min(previous.end)};}}
    let filter_title=if kind=="red" {format!("人气红包 {} {awards}",row.display_title())} else {title.to_owned()};
    let title=filter_title.as_str();
    let joined=server_joined(kind,&v);
    let has_winners=lottery_result::has_winners(kind,&v);
    if joined||has_winners {
        ensure!(result_identity(kind,r.id,&v)?==Some(id),"抽奖身份不匹配");
    }
    if joined {
        row.status="joined".into();row.detail="服务端确认已参与，恢复结果跟踪".into();
    }
    if has_winners {
        if let Some(change)=lottery_result::apply(&mut row,&v) {
            return commit_result(ledger,row,change,view,cfg);
        }
    }
    if joined {
        event_log(view,LogEvent::Join,format!("抽奖 {id} · {}",row.detail));
        ledger.put(row)?;return Ok(());
    }
    if previous.is_none()&&!ended&&!has_winners {notify_discovery(&row,cfg,view);}
    if ended||has_winners||row.end<=now()||num(&v["lot_status"])==2{
        row.status="ended".into();row.detail="已结束或结束时间未知".into();
        // 结束列表不再补查详情，保留当时的条件和跳过说明。已参与和中奖证据已在上方处理。
        if let Some(old)=previous.as_ref().filter(|old|kind=="red"&&matches!(old.status.as_str(),"skipped"|"ended")) {
            if !old.info.requirement.is_empty() {row.info.requirement.clone_from(&old.info.requirement);}
            if !old.detail.is_empty() {row.detail.clone_from(&old.detail);}
        }
        if changed_skip(previous.as_ref(),&row) {event_log(view,LogEvent::Ended,format!("抽奖 {id} · {}",row.detail));}
        ledger.put(row)?;return Ok(());
    }
    if let Err(e)=write_guard(cfg,r,kind,title,row.end,false,&v) {return skip_row(ledger,view,row,previous.as_ref(),e);}
    if kind=="red"&&!detail_verified {return skip_row(ledger,view,row,previous.as_ref(),"等待下一轮核实红包详情");}
    let api=api.before(row.end);
    let check=if kind=="anchor"{policy::anchor_free(&v)}else{policy::red_free(&v,v["_fans"]==true)};
    let needs_follow=match check{Ok(f)=>f,Err(e)=>{return skip_row_event(ledger,view,row,previous.as_ref(),e.to_string(),policy_event(e));}};
    let mut followed_now=false;
    if needs_follow{
        // 红包可能要求关注主播，也可能要求关注发包人，先确定目标再查关注关系。
        let follows_anchor=kind=="anchor"||[3,5].contains(&num(&v["rp_type"]))||v["need_follow"]==true||num(&v["need_follow"])==1;
        let target=match if follows_anchor{Ok(r.anchor)}else{sender_id(&v)} {
            Ok(n) if n>0&&n!=uid=>n,
            _=>return skip_row(ledger,view,row,previous.as_ref(),"关注目标缺失、冲突或为本人"),
        };
        let relation=api.get(MAIN,"/x/relation",&[("fid",target.to_string())]).await;
        let already=match relation.and_then(|data| relation_status(&data,target)) {
            Ok(flag)=>flag,Err(e)=>return skip_row(ledger,view,row,previous.as_ref(),e),
        };
        if !already {
            if let Err(e)=write_guard(cfg,r,kind,title,row.end,true,&v) {return skip_row(ledger,view,row,previous.as_ref(),e);}
            if stop.load(Ordering::Relaxed){return skip_row(ledger,view,row,previous.as_ref(),"监控已暂停");}
            let follow_api=guarded_api(&api,cfg,r,kind,title,row.end,true,&v);
            let followed=if kind=="red"&&!follows_anchor {
                follow_api.post(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/FollowSender",&[("uid",uid.to_string()),("target_uid",target.to_string()),("room_id",r.id.to_string()),("spm_id","444.8.tab.envelopes_follow".into()),("jump_from","".into()),("session_id","".into())]).await
            }else{follow_api.post(MAIN,"/x/relation/modify",&[("fid",target.to_string()),("act","1".into()),("re_src","11".into())]).await};
            if let Err(e)=followed {return skip_row(ledger,view,row,previous.as_ref(),e);}
            event_log(view,LogEvent::Follow,format!("房间 {} 的抽奖已完成关注",r.id));
            followed_now=true;
        }
    }
    if stop.load(Ordering::Relaxed){return skip_row(ledger,view,row,previous.as_ref(),"监控已暂停");}
    if needs_follow {
        let fresh=match recheck_after_relation(&api,r.id,kind,id,&v).await {
            Ok(value)=>value,
            Err(e)=>return skip_row(ledger,view,row,previous.as_ref(),format!("参与前复核失败：{e}")),
        };
        if !room_current(&cfg.lock().unwrap(),r){return Ok(());}
        if server_joined(kind,&fresh) {
            row.status="joined".into();row.detail="服务端确认已参与".into();return ledger.put(row);
        }
        let end=policy::end_at(&fresh);
        if end>0 {row.end=row.end.min(end);}
        v=fresh;
    }
    if now()>=row.end{return skip_row(ledger,view,row,previous.as_ref(),"抽奖已结束，取消请求");}
    if let Err(e)=write_guard(cfg,r,kind,title,row.end,false,&v) {return skip_row(ledger,view,row,previous.as_ref(),e);}
    // 开始参与前先持久化不确定状态；崩溃后账本仍能阻止保留记录被自动重提。
    row.status="uncertain".into();row.detail="请求可能已发送，等待确认".into();ledger.put(row.clone())?;
    let write_started=Arc::new(AtomicBool::new(false));
    let api=guarded_api(&api.before(row.end),cfg,r,kind,title,row.end,kind=="anchor"&&followed_now,&v).with_write_started(write_started.clone());
    let result=if kind=="anchor"{api.join_anchor(r.id,id,followed_now).await}
    else{api.join_red(uid,r.anchor,r.id,id).await};
    finish_join(&mut row,result,write_started.load(Ordering::Relaxed));
    if row.status=="skipped" {let reason=row.detail.clone();return skip_row(ledger,view,row,previous.as_ref(),reason);}
    let event=if row.status=="joined" {LogEvent::Join}else{LogEvent::Always};
    let key=crate::notification::RecordId::new(&row);
    let (notice,label)=match row.status.as_str(){
        "joined"=>(crate::notification::Kind::Joined(key),"参与成功"),
        "rejected"=>(crate::notification::Kind::Failed(key),"参与被拒绝"),
        _=>(crate::notification::Kind::Failed(key),"参与待确认"),
    };
    let message=format!("房间 {} · {} · {}",row.room,row.display_title(),row.detail);
    ledger.put(row)?;
    event_log(view,event,format!("抽奖 {id} · {label} · {message}"));
    let config=cfg.lock().unwrap().clone();
    crate::notification::enqueue(&mut view.lock().unwrap(),&config,notice,label,message);Ok(())
}
fn notify_discovery(row:&Record,cfg:&RuntimeConfig,view:&Shared){
    let host=if row.info.host.trim().is_empty(){"未知主播"}else{row.info.host.trim()};
    let message=format!("主播 {host} · {} · {}",if row.kind=="anchor"{"天选"}else{"红包"},row.display_title());
    event_log(view,LogEvent::Discovery,format!("发现 {message}"));
    let config=cfg.lock().unwrap().clone();
    let kind=if row.kind=="red" {crate::notification::Kind::RedDiscovery(row.room)}else{crate::notification::Kind::Discovery(row.room)};
    crate::notification::enqueue(&mut view.lock().unwrap(),&config,kind,"发现新抽奖",message);
}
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
/// 只有按红包 ID 查询的 HTTP 响应允许完全省略 ID，非法值不能当作省略。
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
        Err(e)=>{log(view,format!("房间 {room} 开奖响应已忽略：{e}"));return Ok(());}
    };
    let Some(previous)=ledger.lookup(uid,room,kind,id)? else{return Ok(());};
    let mut row=previous.clone();
    let recovered=matches!(row.status.as_str(),"uncertain"|"rejected")&&server_joined(kind,v);
    if recovered {
        row.status="joined".into();row.detail="服务端确认已参与，恢复结果跟踪".into();
        if row.end==0 {row.end=policy::end_at(v);}
    }
    if let Some(change)=lottery_result::apply(&mut row,v) {commit_result(ledger,row,change,view,config)?;}
    else if recovered {ledger.put(row)?;event_log(view,LogEvent::Join,format!("抽奖 {id} 已同步服务端参与状态"));}
    else if row.info!=previous.info {ledger.put(row)?;}
    Ok(())
}
fn commit_result(ledger:&mut Ledger,row:Record,change:Change,view:&Shared,config:&RuntimeConfig)->Result<()> {
    let host=if row.info.host.trim().is_empty(){"未知主播"}else{row.info.host.trim()};
    let message=format!("主播 {host} · {} · 抽奖 {} · {}",row.display_title(),row.id,row.detail);
    let key=crate::notification::RecordId::new(&row);
    ledger.put(row)?;
    match change {
        Change::Won=>{
            event_log(view,LogEvent::Win,format!("中奖：{message}"));
            let cfg=config.lock().unwrap().clone();
            crate::notification::enqueue(&mut view.lock().unwrap(),&cfg,crate::notification::Kind::Win(key),"本人中奖提醒",message);
        }
        Change::PrizeUpdated=>event_log(view,LogEvent::Win,format!("中奖明细更新：{message}")),
        Change::Lost=>event_log(view,LogEvent::Ended,message),
    }
    Ok(())
}
/// 多个兼容字段可以缺失，但存在的非零 ID 必须一致，防止串用活动身份。
fn lottery_id(kind:&str,v:&Value)->Result<u64>{
    let keys=id_fields(kind);
    let mut id=0;
    for key in keys{let n=num(&v[*key]);if n>0{ensure!(id==0||id==n,"抽奖ID字段冲突");id=n;}}
    Ok(id)
}
/// 这些状态已有提交或结果证据；仅发现、跳过及未参与的结束状态不阻止后续重新判断。
fn submitted(status:&str)->bool { ["uncertain","rejected","joined","win","lose","result_unknown"].contains(&status) }
fn server_joined(kind:&str,v:&Value)->bool {
    (kind=="anchor"&&num(&v["status"])==2)||(kind=="red"&&num(&v["user_status"])==1)
}
fn sender_id(v:&Value)->Result<u64> {
    let mut uid=0;
    for field in [&v["sender_uinfo"]["uid"],&v["sender_info"]["uid"],&v["senderInfo"]["uid"],&v["sender_uid"]] {
        let candidate=num(field);
        if candidate>0 {ensure!(uid==0||uid==candidate,"红包发送人身份冲突，取消关注");uid=candidate;}
    }
    Ok(uid)
}
fn relation_status(data:&Value,target:u64)->Result<bool> {
    ensure!(data.get("mid").is_none_or(|mid|lottery_result::positive(mid)==Some(target)),"关注关系目标不匹配");
    match &data["attribute"] {
        n if n==0||n=="0"=>Ok(false),
        n if [1,2,6].contains(&num(n))=>Ok(true),
        _=>anyhow::bail!("关注关系异常或受限，已取消新增关注和参与"),
    }
}
async fn recheck_after_relation(api:&Api,room:u64,kind:&str,id:u64,old:&Value)->Result<Value> {
    let fresh=if kind=="anchor" {api.anchor_check(room).await?} else {
        let list=api.get(LIVE,"/xlive/lottery-interface/v1/popularityRedPocket/RedPocketActiveList",&[("room_id",room.to_string())]).await?;
        check_red_room(&list,room)?;
        let (mut item,fans)=red_detail(&list,id,None)?;
        item["_fans"]=json!(fans);item
    };
    ensure!(result_identity(kind,room,&fresh)?==Some(id),"活动已更换");
    if server_joined(kind,&fresh){return Ok(fresh);}
    ensure!(num(&fresh["lot_status"])!=2&&!lottery_result::has_winners(kind,&fresh),"活动已结束");
    if kind=="anchor" {
        policy::anchor_free(&fresh).map_err(|e|anyhow::anyhow!(e.to_string()))?;
        ensure!(fresh["award_name"]==old["award_name"]&&fresh["require_type"]==old["require_type"],"天选奖品或资格变化");
    }else{
        policy::red_free(&fresh,fresh["_fans"]==true).map_err(|e|anyhow::anyhow!(e.to_string()))?;
        ensure!(fresh["rp_type"]==old["rp_type"]&&fresh["join_requirement"]==old["join_requirement"]&&sender_id(&fresh)?==sender_id(old)?,"红包类型、发包人或条件变化");
    }
    Ok(fresh)
}
fn red_rows(raw:&Value)->Result<&[Value]> {
    if let Some(rows)=raw.as_array().or_else(||raw["lot_info"].as_array()).or_else(||raw["list"].as_array()) {return Ok(rows);}
    if ["list","lot_info"].iter().any(|k|raw.get(*k).is_some())&&raw["list"].is_null()&&raw["lot_info"].is_null(){return Ok(&[]);}
    anyhow::bail!("红包列表结构未知")
}
fn red_detail(detail:&Value,id:u64,list_fans:Option<bool>)->Result<(Value,Option<bool>)> {
    let mut matched=None;
    for item in red_rows(detail)? {
        if lottery_id("red",item)?==id {ensure!(matched.is_none(),"红包详情ID重复");matched=Some(item);}
    }
    Ok((matched.context("红包详情未匹配当前ID")?.clone(),viewer_fans(detail,list_fans)))
}
fn has_time(v:&Value)->bool {
    ["end_time","endTime","time","start_time","startTime","last_time","lastTime"].iter().any(|k|v.get(*k).is_some())
}
// 本地服务与纯状态测试覆盖热更新、别名、公平调度、队列背压、取消及补查截止边界。
#[cfg(test)]mod tests{
    use super::*;
    mod parity { include!("lottery_parity_tests.rs"); }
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
    fn configured_room(config:&RuntimeConfig,source:u64)->Room {let mut rooms=Vec::new();sync_rooms(&mut rooms,&config.lock().unwrap());rooms.into_iter().find(|room|room.source==source).unwrap()}
    struct LocalServer {endpoint:String,requests:Arc<Mutex<Vec<String>>>,stop:Arc<AtomicBool>,thread:Option<std::thread::JoinHandle<()>>}
    impl Drop for LocalServer {fn drop(&mut self){self.stop.store(true,Ordering::Relaxed);if let Some(thread)=self.thread.take(){let result=thread.join();if !std::thread::panicking(){result.unwrap();}}}}
    fn local_server(handler:impl Fn(&str,&AtomicBool)->Value+Send+Sync+'static)->LocalServer {
        use std::io::{Read,Write};
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();let endpoint=format!("http://{}",listener.local_addr().unwrap());
        let stop=Arc::new(AtomicBool::new(false));let flag=stop.clone();let requests=Arc::new(Mutex::new(Vec::new()));let received=requests.clone();let handler=Arc::new(handler);
        let thread=std::thread::spawn(move||{
            let mut clients=Vec::new();while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream,_))=>{let received=received.clone();let handler=handler.clone();let flag=flag.clone();clients.push(std::thread::spawn(move||{
                        stream.set_nonblocking(false).unwrap();stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();let mut input=Vec::new();let mut buffer=[0;4096];
                        let header_end=loop {if let Some(end)=input.windows(4).position(|part|part==b"\r\n\r\n"){break end+4;}let count=stream.read(&mut buffer).unwrap_or(0);if count==0||input.len()>65536{return;}input.extend_from_slice(&buffer[..count]);};
                        let headers=String::from_utf8_lossy(&input[..header_end]);let request=headers.lines().next().unwrap_or("").to_string();
                        let length=headers.lines().find_map(|line|{let (key,value)=line.split_once(':')?;key.eq_ignore_ascii_case("content-length").then(||value.trim().parse::<usize>().unwrap())}).unwrap_or(0);
                        while input.len()<header_end+length {let count=stream.read(&mut buffer).unwrap_or(0);if count==0||input.len()>65536{return;}input.extend_from_slice(&buffer[..count]);}
                        received.lock().unwrap().push(request.clone());let data=handler(&request,&flag);let body=json!({"code":0,"data":data}).to_string();
                        let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body);let _=stream.write_all(response.as_bytes());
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
    #[test]fn room_snapshots_keep_alias_name_and_title_separate(){
        let config=runtime_config(Config{rooms:vec![631,41682],..Default::default()});let mut rooms=Vec::new();sync_rooms(&mut rooms,&config.lock().unwrap());
        let view=Arc::new(Mutex::new(crate::model::View::default()));refresh_rooms(&view,&rooms);
        assert!(view.lock().unwrap().rooms.iter().all(|room|room.live.is_none()));
        let value=json!({"by_room_ids":{"41682":{"room_id":41682,"short_id":631,"uid":1950658,"uname":"主播  A","title":"直播标题 · B","live_status":"1"}}});
        for room in &mut rooms {let info=batch_room_info(&value,room).unwrap();apply_room_info(room,info,&config.lock().unwrap(),100);room.connected=true;}
        refresh_rooms(&view,&rooms);
        let expected=vec![RoomSnapshot{source:631,id:41682,name:"主播  A".into(),title:"直播标题 · B".into(),live:Some(1),connected:true},RoomSnapshot{source:41682,id:41682,name:"主播  A".into(),title:"直播标题 · B".into(),live:Some(1),connected:true}];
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
        assert_eq!(next_poll(&rooms,&HashSet::new(),100),Some(0),"newly resolved live room must be polled immediately");
    }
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
        let packet=move |id| json!({"lot_id":id,"room_id":12,"end_time":end,"join_requirement":2,"receive_type":0,"rp_type":0});
        let server=local_server(move |request,_| {
            if request.contains("Anchor/Check") {return json!({});}
            if request.contains("RedPocketActiveList") {
                return json!({"is_fansclub":" TRUE ","list":[packet(31),packet(32),packet(33)]});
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
        let cfg=Config::default();let mut room=Room::new(10);
        apply_room_info(&mut room,room_info(&json!({"room_id":10,"uid":2,"live_status":0,"uname":"主播"})).unwrap(),&cfg,100);
        assert!(room.checked);assert_eq!(room.status_next,340);assert!(next_poll(&[room.clone()],&HashSet::new(),100).is_none());
        room.next=999;
        apply_room_info(&mut room,room_info(&json!({"room_id":10,"uid":2,"live_status":1})).unwrap(),&cfg,200);
        assert_eq!(room.next,0);assert_eq!(room.status_next,260);assert_eq!(room.name,"主播");
        room.next=500;
        apply_room_info(&mut room,room_info(&json!({"room_id":10,"uid":2,"live_status":1})).unwrap(),&cfg,250);
        assert_eq!(room.next,500);
    }
    #[test]fn poll_scheduler_prioritizes_socket_hints_and_skips_busy_or_offline_rooms(){
        let mut rooms:Vec<_>=(1..=47).map(Room::new).collect();
        for room in &mut rooms {room.checked=true;room.live=if room.source>=45{1}else{0};}
        assert_eq!(next_poll(&rooms,&HashSet::new(),100),Some(44));
        rooms[46].urgent=true;assert_eq!(next_poll(&rooms,&HashSet::new(),100),Some(46));
        let busy=HashSet::from([47,45]);assert_eq!(next_poll(&rooms,&busy,100),Some(45));
        rooms[45].next=101;assert!(next_poll(&rooms,&busy,100).is_none());
        rooms[45].next=100;assert_eq!(next_poll(&rooms,&busy,100),Some(45));
    }
    #[test]fn one_socket_hint_is_consumed_for_all_room_aliases(){
        let mut rooms=vec![Room::new(631),Room::new(41682)];
        for room in &mut rooms {room.id=41682;room.checked=true;room.live=1;room.next=0;room.urgent=true;}
        let index=next_poll(&rooms,&HashSet::new(),100).unwrap();let id=rooms[index].id;
        poll_started(&mut rooms,id);
        assert!(next_poll(&rooms,&HashSet::from([id]),100).is_none());
        // 完成时推进所有别名；若准入后又到达新提示，则保留新一轮紧急轮询。
        for room in rooms.iter_mut().filter(|r|r.id==id&&!r.urgent) {room.next=160;}
        assert!(next_poll(&rooms,&HashSet::new(),100).is_none(),"one hint must not create a second poll through another alias");
        for room in &mut rooms {room.next=0;room.urgent=true;}
        assert!(next_poll(&rooms,&HashSet::new(),100).is_some(),"a subsequent hint must still wake the room");
    }
    #[test]fn slow_status_batches_finish_initial_scan_before_refreshing_earlier_rooms(){
        let cfg=Config{poll_seconds:10,..Default::default()};let mut rooms:Vec<_>=(1..=101).map(Room::new).collect();
        let mut time=0;
        for expected_first in [1,51,101] {
            let (sources,batch)=next_status(&rooms,&HashSet::new(),&HashSet::new(),time).unwrap();
            assert!(batch);assert_eq!(sources.first().copied(),Some(expected_first));assert!(sources.len()<=ROOM_BATCH_SIZE);
            time+=12; // 每次成功响应都比已开播房间的状态检查周期更慢。
            for room in rooms.iter_mut().filter(|r|sources.contains(&r.source)) {
                let id=room.source;apply_room_info(room,RoomInfo{id,anchor:id+100,name:String::new(),title:None,live:1},&cfg,time);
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
        let mut relative=json!({"id":3,"current_time":100,"end_time":160});
        freeze_lottery_time(&mut relative,1000);let frozen=num(&relative["end_time"]);
        assert_eq!(frozen,1060);assert!(relative.get("current_time").is_none());
        assert_eq!(policy::end_at(&relative),frozen);
        let mut unknown=json!({"last_time":60});freeze_lottery_time(&mut unknown,1000);assert_eq!(policy::end_at(&unknown),0);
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
                // 调高连接上限后应立即准备令牌，不等待 60 秒轮询周期或阻塞中的读取。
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
        let room=configured_room(&cfg,2);
        let stop=Arc::new(AtomicBool::new(false));
        let view=Arc::new(Mutex::new(crate::model::View::default()));
        let server=local_server(|_,_|panic!("已开奖活动不能触发详情或参与"));
        let api=Api::new(String::new(),stop.clone()).unwrap().with_test_endpoint(server.endpoint.clone());
        let mut ledger=Ledger::load().unwrap();ledger.attach_view(view.clone());
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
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
        assert!(state.notifications[0].body.contains("6 电池"));
        assert_eq!(state.notifications[0].kind.target(),crate::notification::Target::Record(crate::notification::RecordId::new(&state.records[0])));
        assert_eq!(state.logs.iter().filter(|log|log.contains("6 电池")).count(),1);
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
            // 固定补查截止时间只剩最多一秒，而限速等待至少 1.5 秒，发送前必须过期。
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
    #[test]fn optional_logs_read_hot_config_and_keep_errors_visible(){
        let config=runtime_config(Config::default());let view=Arc::new(Mutex::new(crate::model::View::default()));
        for event in [LogEvent::Discovery,LogEvent::Skipped,LogEvent::Room] {event_log(&view,event,"visible");}
        assert_eq!(view.lock().unwrap().logs.len(),3);
        {let mut cfg=config.lock().unwrap();cfg.log_discovery=false;cfg.log_skipped=false;cfg.log_room_events=false;cfg.result_check_enabled=false;}
        view.lock().unwrap().configure_logs(config.lock().unwrap().config.clone());
        for event in [LogEvent::Discovery,LogEvent::Skipped,LogEvent::Room] {event_log(&view,event,"hidden");}
        event_log(&view,LogEvent::Always,"network/safety/win");assert_eq!(view.lock().unwrap().logs.len(),4);
        assert!(!local_skip("网络连接失败或超时"));assert!(!local_skip("资格字段缺失"));assert!(!local_skip("弹幕认证失败"));assert!(!local_skip("提交网络异常，结果未知；不自动重提"));
        assert!(local_skip("监控已暂停"));assert!(local_skip("自动关注已关闭，取消未发送请求"));
        config.lock().unwrap().log_skipped=true;
        view.lock().unwrap().configure_logs(config.lock().unwrap().config.clone());
        event_log(&view,LogEvent::Skipped,"restored");assert_eq!(view.lock().unwrap().logs.len(),5);
    }
    #[test]fn policy_skips_distinguish_known_conditions_from_unsafe_payloads(){
        for (kind,v) in [
            ("anchor",json!({"join_type":1})),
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
    #[test]fn skipped_logs_compare_persisted_status_and_reason(){
        let mut row=sample_row();row.status="skipped".into();row.detail="仅监控，自动参与未开启".into();
        assert!(changed_skip(None,&row));assert!(!changed_skip(Some(&row),&row));
        let mut repeated=row.clone();repeated.updated=999;assert!(!changed_skip(Some(&row),&repeated));
        repeated.detail="奖品名称命中排除关键词".into();assert!(changed_skip(Some(&row),&repeated));
        repeated=row.clone();repeated.status="found".into();assert!(changed_skip(Some(&repeated),&row));
        let mut ledger=Ledger::default();ledger.rows=vec![row.clone()];let config=runtime_config(Config{log_skipped:false,..Default::default()});let view=Arc::new(Mutex::new(crate::model::View::default()));
        // 相同记录在访问存储前返回，因此本测试既不写真实历史文件，也不使用网络。
        view.lock().unwrap().configure_logs(config.lock().unwrap().config.clone());
        skip_row(&mut ledger,&view,row.clone(),Some(&row),row.detail.clone()).unwrap();assert_eq!(ledger.rows,vec![row]);assert!(view.lock().unwrap().logs.is_empty());
    }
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
}
