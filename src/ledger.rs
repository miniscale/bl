//! 参与账本：持久化防重依据、参与状态和已确认结果，并向界面发布快照。
//!
//! 单条更新和批量过期都先提交数据库，再更新内存和界面。保存失败时，读者仍看到上次提交的状态。
//! 内存只缓存近期记录和仍需跟踪的活动，查重时还要考虑已移出内存的历史。
use crate::model::{now,Shared};
#[cfg(test)] use crate::store;
use std::{cell::OnceCell, collections::HashMap};
use anyhow::{Context,Result};
use crate::database;
pub use crate::record::{
    Record, RecordId, MONITOR_ONLY, RECENT_RECORDS, RESULT_RECOVERY_SECONDS, SUBMITTED_STATUSES,
};
// Keep the historical path for the display boundary test; production code imports this from
// `record` directly.
#[cfg(test)]
pub use crate::record::HINT_RETENTION_SECONDS;
#[cfg(test)] use std::fs;
const TRIM_BATCH:usize=500;
#[derive(Default)]pub struct Ledger {
    pub rows:Vec<Record>,view:Option<Shared>,
    // 首次查找天选或红包时才建立内存索引。提交成功后追加下标，重载工作集或移除行时丢弃索引。
    positions: OnceCell<HashMap<RecordId, usize>>,
    db:Option<rusqlite::Connection>,
    // 数据库完全不可写时也要拦住旧任务。下次成功延期必须覆盖本次观察到的最晚截止时间。
    blocked_follows:std::cell::RefCell<HashMap<(u64,u64),u64>>,
    loaded_version:i64,
    stamp:Option<DatabaseStamp>,
    // 全库记录数。裁剪工作集不减此值，旧记录重新进入内存也不增加此值。
    total:usize,
    next_trim:usize,
    // 零表示下轮立即扫描，既用于首次检查，也用于新增的无开奖时间待确认项。
    // 没有待确认记录时取最大值。记录提前结案时可沿用旧期限，最多多扫一次。
    next_expiry:u64,
}
// 独占借用保证从查账到首次写入之间，索引不会因其他事件或裁剪失效。
pub(crate) struct LedgerEntry<'a> {
    ledger: &'a mut Ledger,
    key: (u64, u64, String, u64),
    initial: Option<Position>,
}
// 命中内存时保留下标，命中归档时保留查出的记录。两者都没有才算首次发现。
struct Position {
    index: Option<usize>,
    archived: Option<Record>,
}
impl Position {
    fn previous<'a>(&'a self, ledger: &'a Ledger) -> Option<&'a Record> {
        self.index.map(|i| &ledger.rows[i]).or(self.archived.as_ref())
    }
}
impl LedgerEntry<'_> {
    // 同一账号对同一目标只留一项取关任务，结束时间覆盖最后开奖的那一场。
    // 仅确认新增关注且传入发送时间时可建任务。原本已关注时只延长已有任务，避免将用户的关注纳入清理。
    pub(crate) fn track_follow(&self,target:u64,end:u64,created:Option<u64>)->Result<()> {
        let key=(self.key.0,target);
        let mut blocked=self.ledger.blocked_follows.borrow_mut();
        let end=end.max(blocked.get(&key).copied().unwrap_or_default());
        let result=database::track_follow(self.ledger.connection()?,self.key.0,target,end,created);
        if result.is_err() {blocked.insert(key,end);} else {blocked.remove(&key);}
        result
    }
    pub(crate) fn review_follow(&self,target:u64,created:u64)->Result<()> {
        database::review_follow(self.ledger.connection()?,&self.key,target,created)
    }
    pub(crate) fn resolve_follow(&self,target:u64)->Result<()> {
        database::resolve_follow(self.ledger.connection()?,self.key.0,target)
    }
    // 仅在创建时间为正时登记取关任务。解除核对标记与登记任务一同提交，失败时保留原核对项。
    pub(crate) fn confirm_follow(&self,target:u64,end:u64,created:u64)->Result<()> {
        let tx=self.ledger.connection()?.unchecked_transaction()?;
        if created>0 {database::track_follow(&tx,self.key.0,target,end,Some(created))?;}
        database::resolve_follow(&tx,self.key.0,target)?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn needs_review(&self,target:u64)->Result<bool> {
        Ok(self.ledger.follow_reviews(self.key.0)?.contains(&target))
    }
    pub(crate) fn forget_follow(&self,target:u64)->Result<()> {
        self.ledger.finish_follow(self.key.0,target)
    }
    /// 首次写入尝试会消耗原位置，后续写入需重新查账，以免使用插入或裁剪前的下标。
    pub(crate) fn previous(&self) -> Option<&Record> {
        self.initial.as_ref()?.previous(self.ledger)
    }
    pub(crate) fn put(&mut self, row: Record) -> Result<()> {
        let (uid, room, kind, id) = &self.key;
        anyhow::ensure!((row.uid, row.room, &row.kind, row.id) == (*uid, *room, kind, *id), "账本写入身份不一致");
        match self.initial.take() {
            Some(position) => self.ledger.update(position, row, now(), Ledger::save_rows),
            None => self.ledger.put(row),
        }
    }
}
// 同一连接的 data_version 用于发现其他连接的提交。复用缓存前再比较文件元数据，检查文件替换或截断的迹象。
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
impl Ledger {
    fn connection(&self)->Result<&rusqlite::Connection> {self.db.as_ref().context("未打开账本")}
    pub(crate) fn follow_reviews(&self,uid:u64)->Result<Vec<u64>> {
        database::follow_reviews(self.connection()?,uid)
    }
    pub(crate) fn due_follow(&self,uid:u64,time:u64)->Result<Option<(u64,u64)>> {
        let blocked=self.blocked_follows.borrow();
        if blocked.is_empty() {return database::due_follow(self.connection()?,uid,time);}
        database::due_follow_unless(self.connection()?,uid,time,|target|blocked.contains_key(&(uid,target)))
    }
    pub(crate) fn finish_follow(&self,uid:u64,target:u64)->Result<()> {
        database::finish_follow(self.connection()?,uid,target)?;
        self.blocked_follows.borrow_mut().remove(&(uid,target));
        Ok(())
    }
    pub(crate) fn retry_follow(&self,uid:u64,target:u64,time:u64)->Result<()> {
        database::retry_follow(self.connection()?,uid,target,time)
    }
    #[cfg(test)]
    pub fn load()->Result<Self>{Self::open(&store::dir())}
    pub(crate) fn open(dir:&std::path::Path)->Result<Self>{
        let db=database::open(dir)?;
        let loaded_version=database::data_version(&db)?;
        let (rows,total)=database::working_set(&db,now())?;
        Ok(Self{rows,total,loaded_version,db:Some(db),..Self::default()})
    }
    // 缓存失效时先放弃旧连接再重新打开。启动监控前另做完整性检查，恢复或维护期间发生外部提交则要求重试。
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
    // 数据库按保留期删掉抽奖记录后，重读工作集和总数。没有删记录时仍可单独裁剪内存。
    pub fn maintain(&mut self,history_days:u64,log_days:u64)->Result<()> {
        let db=self.db.as_mut().context("未打开账本")?;
        let time=now();
        if database::maintenance(db,history_days,log_days,time)?==0 {
            // 没有新事件时，开奖时间或提示保留期也可能已经过去。
            if self.trim_working_set(time) {self.publish();}
            return Ok(());
        }
        (self.rows,self.total)=database::working_set(db,time)?;
        self.positions.take();
        self.next_trim=self.rows.len()+TRIM_BATCH;
        self.publish();Ok(())
    }
    pub fn save_rooms(&mut self,rooms:&[crate::model::RoomSnapshot])->Result<()> {
        database::save_rooms(self.db.as_mut().context("未打开账本")?,rooms)
    }
    pub(crate) fn save_stream_events(&mut self, events: &[crate::model::StreamEvent]) -> Result<()> {
        database::save_stream_events(self.db.as_mut().context("未打开账本")?, events)
    }
    pub fn restore_hosts(&self,view:&Shared,sources:&[u64]) {
        let Some(db)=&self.db else {return};
        match database::saved_hosts(db,sources) {
            Ok(rooms)=>{
                let mut state=view.lock().unwrap();
                if state.rooms.is_empty() && !rooms.is_empty() {state.rooms=rooms;state.rooms_revision+=1;state.revision+=1;}
            }
            Err(e)=>view.lock().unwrap().log(format!("读取已保存的主播名失败：{e:#}")),
        }
    }
    /// 立即发布恢复的工作集。后续快照反映已提交的变化和内存裁剪，保留全库记录总数。
    /// 快照保留账号与原始状态；经过开奖时间本身不构成中奖或未中奖证据。
    pub fn attach_view(&mut self,view:Shared){self.view=Some(view);self.publish();}
    /// 详情日志与账本分开保存。启动时用已有的有效名单修复旧版遗留的发现/跳过状态，避免等待不会再来的新推送。
    pub(crate) fn reconcile_logged_draws(&mut self,view:&Shared)->Result<usize> {
        let candidates=self.rows.iter().filter(|row|matches!(row.status.as_str(),"found"|"skipped")
            && matches!(row.kind.as_str(),"red"|"anchor")).cloned().collect::<Vec<_>>();
        let mut reconciled=0;
        for mut row in candidates {
            let winners=crate::lottery_result::winner_list::load(&row,view);
            if winners.entries.is_empty(){continue;}
            if row.status=="found" {row.detail="已收到获奖名单，活动已结束".into();}
            row.status="ended".into();
            // 历史对账不是新活动，尤其不能让缺少开奖时间的旧红包按本次启动时间排序。
            let position=self.locate(row.uid,row.room,&row.kind,row.id)?;
            let updated=row.updated;
            self.update(position,row,updated,Self::save_rows)?;
            reconciled+=1;
        }
        Ok(reconciled)
    }
    fn publish(&self){
        if let Some(view)=&self.view {
            let mut view=view.lock().unwrap();
            let total=self.total.max(self.rows.len());
            if view.records!=self.rows || view.record_total!=total {view.record_total=total;view.records=self.rows.clone();view.records_revision+=1;view.revision+=1;}
        }
    }
    #[cfg(test)]
    pub fn find(&self,uid:u64,room:u64,kind:&str,id:u64)->Option<&Record>{self.rows.iter().find(|r|r.uid==uid&&r.room==room&&r.kind==kind&&r.id==id)}
    #[cfg(test)]
    pub fn lookup(&self,uid:u64,room:u64,kind:&str,id:u64)->Result<Option<Record>> {
        Ok(self.locate(uid,room,kind,id)?.previous(self).cloned())
    }
    // 仅当全库还有工作集之外的记录时才需回查。数据库读取错误必须上抛，否则可能把旧活动当成首次发现。
    fn lookup_archived(&self,uid:u64,room:u64,kind:&str,id:u64)->Result<Option<Record>> {
        match &self.db {Some(db) if self.total>self.rows.len()=>database::lookup(db,uid,room,kind,id),_=>Ok(None)}
    }
    fn locate(&self,uid:u64,room:u64,kind:&str,id:u64)->Result<Position> {
        let key = RecordId::from_parts(uid, room, kind, id);
        let index = if key.kind() == kind {
            let positions = self.positions.get_or_init(|| {
                let mut positions = HashMap::with_capacity(self.rows.len());
                for (i, row) in self.rows.iter().enumerate() {
                    let key = RecordId::new(row);
                    if key.kind() == row.kind { positions.entry(key).or_insert(i); }
                }
                positions
            });
            positions.get(&key).copied()
        } else {
            // 历史记录可能保留其他类型，不能把未知名称折叠到天选键上。
            self.rows.iter().position(|r|r.uid==uid&&r.room==room&&r.kind==kind&&r.id==id)
        };
        let archived=if index.is_none() {self.lookup_archived(uid,room,kind,id)?} else {None};
        Ok(Position{index,archived})
    }
    pub(crate) fn entry(&mut self,uid:u64,room:u64,kind:&str,id:u64)->Result<LedgerEntry<'_>> {
        let position=self.locate(uid,room,kind,id)?;
        Ok(LedgerEntry{ledger:self,key:(uid,room,kind.to_owned(),id),initial:Some(position)})
    }
    fn save_rows(&mut self,rows:&[Record])->Result<()> {
        database::save(self.db.as_mut().context("未打开账本")?,rows)
    }
    pub fn put(&mut self,row:Record)->Result<()> {
        let position=self.locate(row.uid,row.room,&row.kind,row.id)?;
        self.update(position,row,now(),Self::save_rows)
    }
    pub fn expire_results(&mut self,time:u64)->Result<usize> {
        let mut db=self.db.take().context("未打开账本")?;
        // 先保留批量保存的结果，出错时也要把连接放回账本，供下一轮重试。
        let result=self.expire_results_with(time,|rows|database::save(&mut db,rows));
        self.db=Some(db);result
    }
    // 上次扫描已知下一个截止秒。到期时先在副本上批量转换，保存成功后才替换原行并推进下次检查时间。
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
            // 过期只停止主动补查。迟到的完整名单要证明未中奖，还得知道过期前是否确认过参与。
            row.info.joined_before_expiry=row.status=="joined";
            row.status="result_unknown".into();row.updated=time;
            if !row.detail.is_empty(){row.detail.push('\n');}
            row.detail.push_str(if row.end==0 {"开奖时间未知，已停止主动补查；结果未知，请手动核对官方记录"}
                else {"开奖已满24小时，已停止主动补查；结果未知，请手动核对官方记录"});
        }
        save(&next)?;
        for (index,row) in indices.into_iter().zip(next){self.rows[index]=row;}
        if count>=TRIM_BATCH {self.trim_working_set(time);}
        self.next_expiry=next_expiry;self.publish();Ok(count)
    }
    // 按更新时间在下标数组中选出最近千条，同秒时优先保留靠前的行。无需对整个工作集排序。
    // 再按原顺序保留选中行和仍需跟踪的活动。裁剪只影响内存和界面，不删除数据库记录。
    fn trim_working_set(&mut self,time:u64)->bool {
        let len=self.rows.len();
        // 最近千条是保留基数。额外活动可能全部仍需跟踪，按裁剪后的实际长度再累积一批才触发下次单条写入裁剪。
        if len<RECENT_RECORDS+TRIM_BATCH {return false;}
        let mut order:Vec<_>=(0..len).collect();
        order.select_nth_unstable_by_key(RECENT_RECORDS,|&i|(std::cmp::Reverse(self.rows[i].updated),i));
        let mut keep=vec![false;len];
        for i in order.into_iter().take(RECENT_RECORDS){keep[i]=true;}
        let mut flags=keep.into_iter();
        self.rows.retain(|r|flags.next().unwrap() || r.keep_in_working_set(time));
        if self.rows.len()!=len { self.positions.take(); }
        self.next_trim=self.rows.len()+TRIM_BATCH;
        self.rows.len()!=len
    }
    // 注入保存函数，使状态转换与发布测试无需接触用户的真实历史文件。
    #[cfg(test)]
    fn put_with(&mut self,row:Record,time:u64,save:impl FnOnce(&[Record])->Result<()>)->Result<()> {
        let position=self.locate(row.uid,row.room,&row.kind,row.id)?;
        self.update(position,row,time,|_,rows|save(rows))
    }
    fn update(&mut self,position:Position,mut row:Record,time:u64,save:impl FnOnce(&mut Self,&[Record])->Result<()>)->Result<()> {
        let deadline=if !row.awaiting_result(){u64::MAX}else if row.end==0{0}else{row.result_deadline()};
        if let Some(previous)=position.previous(self) {
            // 比较时忽略调用方带来的时间差。若其他内容都没变，就不写盘，也不刷新排序、提示保留期和界面版本。
            row.updated=previous.updated;
            if *previous==row{return Ok(());}
        }
        let Position{index,archived}=position;
        row.updated=time;
        save(self,std::slice::from_ref(&row))?;
        self.next_expiry=self.next_expiry.min(deadline);
        if let Some(i)=index {self.rows[i]=row.clone();}else{
            // 更新已移出工作集的旧记录时也会追加一行。只有归档查询同样未命中时才增加全库总数。
            let key = RecordId::new(&row);
            if let Some(positions) = self.positions.get_mut().filter(|_| key.kind() == row.kind) {
                positions.insert(key, self.rows.len());
            }
            self.rows.push(row.clone());if archived.is_none() {self.total+=1;}
        }
        // 单条写入按工作集增长量触发裁剪，避免每次写入都重扫。若移除了行，需整体发布以同步下标。
        if self.rows.len()>=self.next_trim && self.trim_working_set(time) {
            self.publish();return Ok(());
        }
        // 未裁剪时视图与账本下标仍对应，只替换变化的那一行。记录版本供展示快照和补查索引判断是否失效。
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
    #[test]
    fn runtime_trim_archives_only_stale_unverified_hints_outside_the_latest_thousand() {
        let mut ledger=Ledger::default();
        let time=HINT_RETENTION_SECONDS+100;
        let mut rows=vec![
            Record{id:1,end:0,updated:100,..row("found")},
            Record{id:2,end:0,updated:101,..row("found")},
            Record{id:3,end:0,..row("joined")},
            Record{id:4,end:0,..row("skipped")},
        ];
        rows.extend((5..1500).map(|id|Record{id,updated:id+100,..row("ended")}));
        ledger.total=rows.len();
        ledger.rows=rows;
        let view=Arc::new(Mutex::new(View::default()));
        ledger.attach_view(view.clone());
        ledger.put_with(Record{id:1500,..row("ended")},time,|_|Ok(())).unwrap();
        assert_eq!(ledger.rows.len(),1002);
        assert_eq!(ledger.rows.iter().take(2).map(|r|r.id).collect::<Vec<_>>(),[2,3]);
        assert_eq!(ledger.locate(1,2,"red",2).unwrap().index,Some(0));
        assert_eq!(ledger.locate(1,2,"red",1).unwrap().index,None);
        assert!(!ledger.rows.iter().any(|r|r.id==4));
        let view=view.lock().unwrap();
        assert_eq!(view.record_total,1500);
        assert_eq!(view.records,ledger.rows);
    }
    #[test]fn loading_history_only_treats_missing_files_as_empty(){
        use std::os::windows::fs::OpenOptionsExt;
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let directory=std::env::temp_dir().join(format!("bili-ledger-load-{}-{stamp}",std::process::id()));
        let missing=directory.join("missing");
        fs::create_dir_all(&missing).unwrap();
        assert!(Ledger::open(&missing).unwrap().rows.is_empty());

        let valid=directory.join("valid");
        fs::create_dir_all(&valid).unwrap();
        let expected=vec![row("uncertain")];
        fs::write(valid.join("records.json"),serde_json::to_vec(&expected).unwrap()).unwrap();
        assert_eq!(Ledger::open(&valid).unwrap().rows,expected);

        let locked=directory.join("locked");
        fs::create_dir_all(&locked).unwrap();
        let path=locked.join("records.json");
        fs::write(&path,serde_json::to_vec(&expected).unwrap()).unwrap();
        let lock=fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(Ledger::open(&locked).is_err());
        drop(lock);

        let broken=directory.join("broken");
        fs::create_dir_all(&broken).unwrap();
        fs::write(broken.join("records.json"),b"broken history").unwrap();
        assert!(Ledger::open(&broken).is_err());

        let oversized=directory.join("oversized");
        fs::create_dir_all(&oversized).unwrap();
        fs::File::create(oversized.join("records.json")).unwrap().set_len(16*1024*1024+1).unwrap();
        assert!(Ledger::open(&oversized).is_err());
        fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn startup_reconciles_existing_valid_winner_logs_into_old_discovery_records()->Result<()> {
        use crate::{lottery_result::log_draw,model::Config};
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let directory=std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target")
            .join(format!("lottery-reconcile-test-{}-{stamp}",std::process::id()));
        fs::create_dir_all(&directory).context("create reconciliation test database directory")?;
        let view=Arc::new(Mutex::new(View::default()));
        view.lock().unwrap().configure_logs(Arc::new(Config::default()));
        let found=Record{end:0,detail:"弹幕发现，等待接口核实".into(),..row("found")};
        let skipped=Record{id:4,end:0,detail:"资格条件不满足".into(),..row("skipped")};
        let draw=serde_json::json!({"award_num":7,"winners":[[2],[3],[4],[5],[6],[7],[8]]});
        log_draw(&found,&draw,&view);
        log_draw(&skipped,&draw,&view);
        let mut ledger=Ledger::open(&directory).context("open reconciliation test database")?;
        ledger.put(found).context("save found reconciliation fixture")?;
        ledger.put(skipped).context("save skipped reconciliation fixture")?;
        ledger.put(Record{id:5,end:0,..row("found")})?;
        drop(ledger);
        let mut ledger=Ledger::open(&directory).context("reload old discovery records")?;
        let original_time=ledger.find(1,2,"red",3).unwrap().updated;
        ledger.attach_view(view.clone());
        assert_eq!(ledger.reconcile_logged_draws(&view)?,2);
        assert_eq!(ledger.find(1,2,"red",3).unwrap().status,"ended");
        assert_eq!(ledger.find(1,2,"red",3).unwrap().detail,"已收到获奖名单，活动已结束");
        assert_eq!(ledger.find(1,2,"red",4).unwrap().status,"ended");
        assert_eq!(ledger.find(1,2,"red",4).unwrap().detail,"资格条件不满足");
        assert_eq!(ledger.reconcile_logged_draws(&view)?,0);
        assert_eq!(view.lock().unwrap().records,ledger.rows);
        drop(ledger);
        let reopened=Ledger::open(&directory)?;
        assert_eq!(reopened.find(1,2,"red",3).unwrap().status,"ended");
        assert_eq!(reopened.find(1,2,"red",3).unwrap().updated,original_time);
        assert_eq!(reopened.find(1,2,"red",5).unwrap().status,"found");
        drop(reopened);
        fs::remove_dir_all(directory).context("clean up reconciliation test database")?;
        Ok(())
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
    // 最早期限可因新记录提前。失败后在同一秒重试，验证检查时间没有越过尚未提交的批次。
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
    #[test]
    fn indexed_batch_matches_linear_lookup_for_new_and_known_records() -> Result<()> {
        let rows = (1..=2000).map(|id| Record { id, ..row("joined") }).collect::<Vec<_>>();
        let ledger = Ledger { total: rows.len(), rows, ..Default::default() };
        let queries = (1..=4000).rev();
        let start = std::time::Instant::now();
        let expected = queries.clone().map(|id| ledger.rows.iter().position(|r| {
            r.uid == 1 && r.room == 2 && r.kind == "red" && r.id == id
        })).collect::<Vec<_>>();
        let linear = start.elapsed();
        let start = std::time::Instant::now();
        let actual = queries.map(|id| ledger.locate(1, 2, "red", id).map(|p| p.index))
            .collect::<Result<Vec<_>>>()?;
        let indexed = start.elapsed();
        assert_eq!(actual, expected);
        assert_eq!(ledger.positions.get().unwrap().len(), ledger.rows.len());
        eprintln!("4,000 lookups, 2,000 rows: linear {linear:?}, indexed including build {indexed:?}");
        Ok(())
    }
    #[test]
    fn index_survives_failed_insert_and_preserves_unrecognized_types() -> Result<()> {
        let mut ledger = Ledger::default();
        let original = row("joined");
        for kind in ["legacy", "red", "anchor"] {
            ledger.put_with(Record { kind: kind.into(), ..original.clone() }, 10, |_| Ok(()))?;
        }
        assert!(ledger.put_with(Record { id:4, ..original }, 20, |_| anyhow::bail!("disk full")).is_err());
        assert_eq!(ledger.locate(1,2,"red",4)?.index,None);
        assert_eq!(ledger.locate(1,2,"legacy",3)?.index,Some(0));
        assert_eq!(ledger.locate(1,2,"red",3)?.index,Some(1));
        assert_eq!(ledger.locate(1,2,"anchor",3)?.index,Some(2));
        assert_eq!(ledger.positions.get().unwrap().len(),2);
        Ok(())
    }
    #[test]fn replacement_keys_keep_accounts_rooms_and_kinds_distinct(){
        let original=row("joined");let mut ledger=Ledger::default();
        for other in [original.clone(),Record{uid:9,..original.clone()},Record{room:9,..original.clone()},Record{kind:"anchor".into(),..original.clone()}]{ledger.put_with(other,10,|_|Ok(())).unwrap();}
        ledger.put_with(row("win"),20,|changes|{assert_eq!(changes.len(),1);Ok(())}).unwrap();
        let rows=ledger.rows;assert_eq!(rows.len(),4);assert_eq!(rows[0].status,"win");assert!(rows[1..].iter().all(|r|r.status=="joined"));
    }
}
