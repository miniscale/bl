//! 参与账本：持久化防重依据、参与状态和已确认结果，并向界面发布快照。
//!
//! 修改先落盘、再替换内存和发布视图；保存失败时保留旧状态，避免显示未提交的变化。
use crate::{model::{now,Shared},store};
use anyhow::{Context,Result};
use serde::{Serialize,Deserialize};
use crate::database;
#[cfg(test)] use std::fs;
/// 主动补查窗口从开奖时刻起算，重启或重新启用补查均不延长。
pub const RESULT_RECOVERY_SECONDS:u64=24*60*60;
pub const MONITOR_ONLY:&str="仅监控，自动参与未开启";
/// 一条账号、房间、抽奖类别和抽奖 ID 共同确定的记录。
/// joined 表示接口接受参与，uncertain 表示提交结果未知，均不代表中奖。
#[derive(Clone,Debug,PartialEq,Eq,Serialize,Deserialize)]
pub struct Record {
    pub uid:u64, pub room:u64, pub kind:String, pub id:u64, pub title:String,
    pub status:String, pub detail:String, pub end:u64, pub updated:u64,
    #[serde(default, skip_serializing_if="crate::lottery_info::LotteryInfo::is_empty")]
    pub info:crate::lottery_info::LotteryInfo,
}
impl Record {
    // 保留参与筛选用的原始标题。旧账本可能只有格式化的奖池明细。
    pub fn display_title(&self) -> &str {
        if self.kind != "red" || !matches!(self.title.as_str(), "" | "人气红包" | "红包") {
            return &self.title;
        }
        self.info.red_title().unwrap_or(&self.title)
    }
    /// 账号必须进入标识，避免切换账号后错误复用其他账号的参与证据。
    pub fn key(&self)->String{format!("{}:{}:{}:{}",self.uid,self.room,self.kind,self.id)}
    pub fn awaiting_result(&self)->bool {matches!(self.status.as_str(),"joined"|"uncertain")}
    pub fn result_deadline(&self)->u64 {self.end.saturating_add(RESULT_RECOVERY_SECONDS)}
    /// 时间未知的待确认记录立即退出主动补查；达到截止秒时也视为过期。
    pub fn result_expired(&self,time:u64)->bool {self.awaiting_result()&&(self.end==0||time>=self.result_deadline())}
}
#[derive(Default)]pub struct Ledger {
    pub rows:Vec<Record>,view:Option<Shared>,
    db:Option<rusqlite::Connection>,
    loaded_version:i64,
    stamp:Option<DatabaseStamp>,
    total:usize,
    next_trim:usize,
    // 0 表示首次检查。记录被提前移除时，旧值至多让下一次扫描提前一次。
    next_expiry:u64,
}
// data_version 只反映通过 SQLite 提交的变化，文件替换或截断还需单独核验。
#[derive(PartialEq,Eq)]
struct DatabaseStamp {
    path:std::path::PathBuf,
    created:std::time::SystemTime,
    modified:std::time::SystemTime,
    length:u64,
}
impl DatabaseStamp {
    fn read(dir:&std::path::Path)->Result<Self> {
        let path=dir.join("data.db").canonicalize()?;
        let metadata=path.metadata()?;
        Ok(Self{path,created:metadata.created()?,modified:metadata.modified()?,length:metadata.len()})
    }
}
pub(crate) fn legacy(path:&std::path::Path)->Result<Vec<Record>>{
    let Some(data)=store::read_limited(path,16*1024*1024).context("读取旧参与记录失败")? else{return Ok(Vec::new());};
    serde_json::from_slice(&data).map_err(|_|anyhow::anyhow!("旧参与记录损坏，已停止迁移，请先备份修复"))
}
impl Ledger {
    #[cfg(test)]
    pub fn load()->Result<Self>{Self::open(&store::dir())}
    pub(crate) fn open(dir:&std::path::Path)->Result<Self>{
        let db=database::open(dir)?;
        let loaded_version=database::data_version(&db)?;
        let (rows,total)=database::working_set(&db,now())?;
        Ok(Self{rows,total,loaded_version,db:Some(db),..Self::default()})
    }
    // 仅在后台执行。相同连接的 data_version 才能比较，其他连接提交后重新恢复。
    pub fn prepare(dir:&std::path::Path,cfg:&crate::model::Config,cached:Option<Self>,starting:bool)->Result<Self> {
        let mut ledger=match cached {
            Some(ledger) if ledger.stamp.as_ref()==Some(&DatabaseStamp::read(dir)?) && ledger.current()?=>ledger,
            stale=>{drop(stale);Self::open(dir)?},
        };
        if starting {database::check_before_start(dir)?;}
        anyhow::ensure!(ledger.current()?,"恢复期间账本发生变化，请重试");
        ledger.expire_results(now())?;
        ledger.maintain(cfg.history_retention_days,cfg.db_log_retention_days)?;
        ledger.stamp=Some(DatabaseStamp::read(dir)?);
        anyhow::ensure!(ledger.current()?,"维护期间账本发生变化，请重试");
        Ok(ledger)
    }
    fn current(&self)->Result<bool> {
        let db=self.db.as_ref().context("未打开账本")?;
        Ok(self.loaded_version==database::data_version(db)?)
    }
    pub fn maintain(&mut self,history_days:u64,log_days:u64)->Result<()> {
        let db=self.db.as_mut().context("未打开账本")?;
        if database::maintenance(db,history_days,log_days,now())?==0 {return Ok(());}
        (self.rows,self.total)=database::working_set(db,now())?;
        self.publish();Ok(())
    }
    pub fn save_rooms(&mut self,rooms:&[crate::model::RoomSnapshot])->Result<()> {
        database::save_rooms(self.db.as_mut().context("未打开账本")?,rooms)
    }
    /// 立即发布恢复的记录，随后仅发布成功持久化的变化。
    /// 快照保留账号与原始状态；经过开奖时间本身不构成中奖或未中奖证据。
    pub fn attach_view(&mut self,view:Shared){self.view=Some(view);self.publish();}
    fn publish(&self){
        if let Some(view)=&self.view {
            let mut view=view.lock().unwrap();
            let total=self.total.max(self.rows.len());
            if view.records!=self.rows || view.record_total!=total {view.record_total=total;view.records=self.rows.clone();view.records_revision+=1;view.revision+=1;}
        }
    }
    pub fn find(&self,uid:u64,room:u64,kind:&str,id:u64)->Option<&Record>{self.rows.iter().find(|r|r.uid==uid&&r.room==room&&r.kind==kind&&r.id==id)}
    // 未命中内存时仍须查询完整账本。读取错误上抛，禁止误判为首次发现。
    pub fn lookup(&self,uid:u64,room:u64,kind:&str,id:u64)->Result<Option<Record>> {
        if let Some(row)=self.find(uid,room,kind,id){return Ok(Some(row.clone()));}
        match &self.db {Some(db) if self.total>self.rows.len()=>database::lookup(db,uid,room,kind,id),_=>Ok(None)}
    }
    pub fn put(&mut self,row:Record)->Result<()> {
        self.update(row,now(),|ledger,rows|database::save(ledger.db.as_mut().context("未打开账本")?,rows))
    }
    pub fn expire_results(&mut self,time:u64)->Result<usize> {
        let mut db=self.db.take().context("未打开账本")?;
        let result=self.expire_results_with(time,|rows|database::save(&mut db,rows));
        self.db=Some(db);result
    }
    // 一次事务仅更新已过期记录，保留原参与说明和防重身份。
    fn expire_results_with(&mut self,time:u64,save:impl FnOnce(&[Record])->Result<()>)->Result<usize> {
        if time<self.next_expiry {return Ok(0);}
        let mut next_expiry=u64::MAX;
        let mut indices=Vec::new();
        for (i,row) in self.rows.iter().enumerate().filter(|(_,row)|row.awaiting_result()) {
            if row.result_expired(time) {indices.push(i);} else {next_expiry=next_expiry.min(row.result_deadline());}
        }
        let count=indices.len();
        if count==0 {self.next_expiry=next_expiry;return Ok(0);}
        let mut next:Vec<_>=indices.iter().map(|&i|self.rows[i].clone()).collect();
        for row in &mut next {
            row.info.joined_before_expiry=row.status=="joined";
            row.status="result_unknown".into();row.updated=time;
            if !row.detail.is_empty(){row.detail.push('\n');}
            row.detail.push_str(if row.end==0 {"开奖时间未知，已停止主动补查；结果未知，请手动核对官方记录"}
                else {"开奖已满24小时，已停止主动补查；结果未知，请手动核对官方记录"});
        }
        save(&next)?;
        for (index,row) in indices.into_iter().zip(next){self.rows[index]=row;}
        self.next_expiry=next_expiry;self.publish();Ok(count)
    }
    // 注入保存函数，使状态转换与发布测试无需接触用户的真实历史文件。
    #[cfg(test)]
    fn put_with(&mut self,row:Record,time:u64,save:impl FnOnce(&[Record])->Result<()>)->Result<()> {
        self.update(row,time,|_,rows|save(rows))
    }
    fn update(&mut self,mut row:Record,time:u64,save:impl FnOnce(&mut Self,&[Record])->Result<()>)->Result<()> {
        let deadline=if !row.awaiting_result(){u64::MAX}else if row.end==0{0}else{row.result_deadline()};
        let index=self.rows.iter().position(|r|r.uid==row.uid&&r.room==row.room&&r.kind==row.kind&&r.id==row.id);
        let archived=if index.is_none() {self.lookup(row.uid,row.room,&row.kind,row.id)?} else {None};
        let previous=index.map(|i|&self.rows[i]).or(archived.as_ref());
        if let Some(previous)=previous {
            row.updated=previous.updated;
            if *previous==row{return Ok(());}
        }
        row.updated=time;
        save(self,std::slice::from_ref(&row))?;
        self.next_expiry=self.next_expiry.min(deadline);
        if let Some(i)=index {self.rows[i]=row.clone();}else{
            self.rows.push(row.clone());if archived.is_none() {self.total+=1;}
        }
        // 持续运行时也限制已结束记录的快照。保留活动、待补查项和最近的记录。
        if self.rows.len()>=self.next_trim.max(1500) {
            let mut order:Vec<_>=(0..self.rows.len()).collect();
            order.sort_by_key(|&i|std::cmp::Reverse(self.rows[i].updated));
            let mut keep=vec![false;self.rows.len()];
            for i in order.into_iter().take(1000){keep[i]=true;}
            let mut flags=keep.into_iter();
            self.rows.retain(|r|flags.next().unwrap() || r.end>time || r.awaiting_result() || (r.end==0 && !matches!(r.status.as_str(),"win"|"lose"|"ended"|"result_unknown")));
            self.next_trim=self.rows.len()+500;
            self.publish();return Ok(());
        }
        if let Some(view)=&self.view {
            let mut view=view.lock().unwrap();
            if let Some(i)=index {view.records[i]=row;}else{view.records.push(row);}
            view.record_total=self.total.max(self.rows.len());view.records_revision+=1;view.revision+=1;
        }
        Ok(())
    }
}
// 用注入式持久化验证失败不发布、重复数据不写盘、过期边界及账号隔离。
#[cfg(test)]mod tests{
    use super::*;
    use crate::model::View;
    use std::sync::{Arc,Mutex};
    fn row(status:&str)->Record{Record{uid:1,room:2,kind:"red".into(),id:3,title:"test".into(),status:status.into(),detail:"monitor".into(),end:100,updated:1,info:Default::default()}}
    #[test]fn loading_history_only_treats_missing_files_as_empty(){
        use std::os::windows::fs::OpenOptionsExt;
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let directory=std::env::temp_dir().join(format!("bili-ledger-load-{}-{stamp}",std::process::id()));
        fs::create_dir_all(&directory).unwrap();let path=directory.join("records.json");
        assert!(legacy(&path).unwrap().is_empty());
        let expected=vec![row("uncertain")];fs::write(&path,serde_json::to_vec(&expected).unwrap()).unwrap();
        let lock=fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(legacy(&path).is_err());
        drop(lock);
        assert_eq!(legacy(&path).unwrap(),expected);
        fs::write(&path,b"broken history").unwrap();assert!(legacy(&path).is_err());
        fs::File::create(&path).unwrap().set_len(16*1024*1024+1).unwrap();assert!(legacy(&path).is_err());
        fs::remove_dir_all(directory).unwrap();
    }
    #[test]fn result_recovery_stops_at_the_exact_deadline_for_both_lottery_types(){
        for kind in ["red","anchor"] {for status in ["joined","uncertain"] {
            let record=Record{kind:kind.into(),..row(status)};
            assert!(!record.result_expired(99));assert!(!record.result_expired(86499));assert!(record.result_expired(86500));
            assert!(Record{end:0,..record.clone()}.result_expired(0));
            assert!(!Record{end:u64::MAX-1,..record}.result_expired(u64::MAX-1));
        }}
        for status in ["found","skipped","win","lose","result_unknown","ended"] {assert!(!row(status).result_expired(u64::MAX));}
    }
    #[test]fn next_expiry_tracks_committed_changes_and_retries_failed_saves(){
        let mut ledger=Ledger::default();
        ledger.expire_results_with(50,|_|panic!()).unwrap();assert_eq!(ledger.next_expiry,u64::MAX);
        ledger.put_with(row("joined"),60,|_|Ok(())).unwrap();assert_eq!(ledger.next_expiry,86500);
        ledger.put_with(Record{id:4,end:80,..row("uncertain")},70,|_|Ok(())).unwrap();assert_eq!(ledger.next_expiry,86480);
        ledger.expire_results_with(86479,|_|panic!()).unwrap();
        assert!(ledger.expire_results_with(86480,|_|anyhow::bail!("disk full")).is_err());
        assert_eq!(ledger.next_expiry,86480);
        assert_eq!(ledger.expire_results_with(86480,|_|Ok(())).unwrap(),1);assert_eq!(ledger.next_expiry,86500);
        ledger.put_with(Record{id:5,end:0,..row("joined")},86481,|_|Ok(())).unwrap();assert_eq!(ledger.next_expiry,0);
        assert_eq!(ledger.expire_results_with(86482,|_|Ok(())).unwrap(),1);
        assert_eq!(ledger.expire_results_with(86500,|_|Ok(())).unwrap(),1);assert_eq!(ledger.next_expiry,u64::MAX);
    }
    #[test]fn restored_expired_backlog_is_saved_once_and_keeps_history_and_accounts(){
        let mut ledger=Ledger{rows:vec![row("joined"),Record{uid:9,kind:"anchor".into(),..row("uncertain")},Record{id:4,end:101,..row("joined")},Record{id:5,..row("win")},Record{id:6,end:0,..row("uncertain")}],..Default::default()};
        let view=Arc::new(Mutex::new(View::default()));ledger.attach_view(view.clone());let mut saves=0;
        assert_eq!(ledger.expire_results_with(86500,|rows|{saves+=1;assert_eq!(rows.len(),3);Ok(())}).unwrap(),3);assert_eq!(saves,1);
        for index in [0,1,4] {assert_eq!(ledger.rows[index].status,"result_unknown");assert!(ledger.rows[index].detail.starts_with("monitor\n"));assert!(ledger.rows[index].detail.contains("已停止主动补查"));}
        assert!(ledger.rows[0].info.joined_before_expiry);assert!(!ledger.rows[1].info.joined_before_expiry);
        assert_eq!(ledger.rows[1].uid,9);assert_eq!(ledger.rows[2].status,"joined");assert_eq!(ledger.rows[3].status,"win");
        assert_eq!(view.lock().unwrap().records,ledger.rows);
        let restored:Vec<Record>=serde_json::from_slice(&serde_json::to_vec(&ledger.rows).unwrap()).unwrap();
        let mut restored=Ledger{rows:restored,..Default::default()};assert_eq!(restored.expire_results_with(86500,|_|panic!("restart must not rewrite retired records")).unwrap(),0);
    }
    #[test]fn failed_expiry_save_preserves_pending_records_and_published_snapshot(){
        let mut ledger=Ledger{rows:vec![row("uncertain")],..Default::default()};let view=Arc::new(Mutex::new(View::default()));ledger.attach_view(view.clone());
        let before=ledger.rows.clone();let revision=view.lock().unwrap().revision;
        assert!(ledger.expire_results_with(86500,|_|anyhow::bail!("test disk failure")).is_err());
        assert_eq!(ledger.rows,before);assert_eq!(view.lock().unwrap().records,before);assert_eq!(view.lock().unwrap().revision,revision);
    }
    #[test]fn unchanged_record_preserves_timestamp_and_skips_storage(){
        let row=row("found");let mut ledger=Ledger{rows:vec![row.clone()],..Default::default()};
        let view=Arc::new(Mutex::new(View::default()));ledger.attach_view(view.clone());let revision=view.lock().unwrap().revision;
        let mut repeated=row.clone();repeated.updated=999;
        ledger.put_with(repeated,999,|_|panic!("unchanged record must not write")).unwrap();
        assert_eq!(ledger.rows,vec![row]);assert_eq!(view.lock().unwrap().revision,revision);
    }
    #[test]fn record_revision_ignores_logs_unchanged_rows_and_failed_saves(){
        let view=Arc::new(Mutex::new(View::default()));let mut ledger=Ledger::default();ledger.attach_view(view.clone());
        assert_eq!(view.lock().unwrap().records_revision,0);
        view.lock().unwrap().log("unrelated UI update");assert_eq!(view.lock().unwrap().records_revision,0);
        ledger.put_with(row("joined"),10,|_|Ok(())).unwrap();assert_eq!(view.lock().unwrap().records_revision,1);
        ledger.put_with(row("joined"),20,|_|panic!("unchanged rows must not save")).unwrap();
        assert_eq!(view.lock().unwrap().records_revision,1);
        assert!(ledger.put_with(row("win"),30,|_|anyhow::bail!("disk failure")).is_err());
        assert_eq!(view.lock().unwrap().records_revision,1);
        ledger.put_with(row("win"),40,|_|Ok(())).unwrap();assert_eq!(view.lock().unwrap().records_revision,2);
    }
    #[test]fn restored_snapshot_preserves_every_status_and_account(){
        let statuses=["joined","uncertain","win","result_unknown","skipped","ended"];
        let rows=statuses.iter().enumerate().map(|(i,status)|Record{id:i as u64,uid:i as u64+1,..row(status)}).collect::<Vec<_>>();
        let restored:Vec<Record>=serde_json::from_slice(&serde_json::to_vec(&rows).unwrap()).unwrap();
        let mut ledger=Ledger{rows:restored,..Default::default()};let view=Arc::new(Mutex::new(View::default()));
        ledger.attach_view(view.clone());assert_eq!(view.lock().unwrap().records,rows);assert_eq!(view.lock().unwrap().revision,1);
        ledger.attach_view(view.clone());assert_eq!(view.lock().unwrap().revision,1);
    }
    #[test]fn committed_changes_publish_immediately_and_failed_writes_publish_nothing(){
        let mut ledger=Ledger::default();let view=Arc::new(Mutex::new(View::default()));ledger.attach_view(view.clone());
        for (i,status) in ["uncertain","joined","result_unknown","win"].iter().enumerate(){
            let next=row(status);ledger.put_with(next,10+i as u64,|_|Ok(())).unwrap();
            let snapshot=view.lock().unwrap();assert_eq!(snapshot.records,ledger.rows);assert_eq!(snapshot.records[0].status,*status);assert_eq!(snapshot.revision,i as u64+1);
        }
        let before=ledger.rows.clone();let revision=view.lock().unwrap().revision;
        assert!(ledger.put_with(row("skipped"),99,|_|anyhow::bail!("test disk failure")).is_err());
        assert_eq!(ledger.rows,before);assert_eq!(view.lock().unwrap().records,before);assert_eq!(view.lock().unwrap().revision,revision);
    }
    #[test]fn empty_restore_clears_a_stale_snapshot(){
        let view=Arc::new(Mutex::new(View{records:vec![row("win")],..Default::default()}));
        Ledger::default().attach_view(view.clone());assert!(view.lock().unwrap().records.is_empty());assert_eq!(view.lock().unwrap().revision,1);
    }
    #[test]fn replacement_keys_keep_accounts_rooms_and_kinds_distinct(){
        let original=row("joined");let mut ledger=Ledger::default();
        for other in [original.clone(),Record{uid:9,..original.clone()},Record{room:9,..original.clone()},Record{kind:"anchor".into(),..original.clone()}]{ledger.put_with(other,10,|_|Ok(())).unwrap();}
        ledger.put_with(row("win"),20,|changes|{assert_eq!(changes.len(),1);Ok(())}).unwrap();
        let rows=ledger.rows;assert_eq!(rows.len(),4);assert_eq!(rows[0].status,"win");assert!(rows[1..].iter().all(|r|r.status=="joined"));
    }
}
