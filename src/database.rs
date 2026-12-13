//! SQLite 是升级后的唯一账本。迁移标记防止库丢失后重新使用过期的 JSON。
use crate::{ledger::Record, model::now, store};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::{fs, path::{Path,PathBuf},time::Duration};

const SCHEMA: &str = "
CREATE TABLE lottery_records(
  seq INTEGER PRIMARY KEY, uid TEXT NOT NULL, room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL,
  status TEXT NOT NULL, updated INTEGER NOT NULL, ends INTEGER NOT NULL, battery INTEGER,
  payload TEXT NOT NULL CHECK(json_valid(payload)), UNIQUE(uid,room,kind,lot));
CREATE INDEX recent ON lottery_records(updated DESC, seq);
CREATE INDEX by_status ON lottery_records(status,updated DESC,seq);
CREATE INDEX by_end ON lottery_records(ends);
CREATE TABLE medal_cache(uid TEXT PRIMARY KEY, payload BLOB NOT NULL);
CREATE TABLE medal_tasks(at INTEGER NOT NULL, uid TEXT NOT NULL, action TEXT NOT NULL, stats TEXT NOT NULL);
CREATE TABLE rooms(source TEXT PRIMARY KEY, room TEXT NOT NULL, name TEXT NOT NULL, title TEXT NOT NULL);
CREATE TABLE operation_logs(at INTEGER NOT NULL, uid TEXT NOT NULL, room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL, status TEXT NOT NULL);
CREATE INDEX log_age ON operation_logs(at);
PRAGMA application_id=1112298066;
PRAGMA user_version=1;";

fn version(db:&Connection)->Result<i64>{
    Ok(db.query_row("PRAGMA user_version",[],|r| r.get(0))?)
}
fn verify(db:&Connection)->Result<()> {
    let app:i64=db.query_row("PRAGMA application_id",[],|r|r.get(0))?;
    ensure!(version(db)?==1 && app==1112298066,"数据库版本或来源不匹配，请检查数据目录和软件版本");
    Ok(())
}
pub fn open(dir:&Path)->Result<Connection>{
    fs::create_dir_all(dir)?;
    let path=dir.join("data.db");
    let marker=dir.join("sqlite-v1.ready");
    let established=marker.try_exists()?;
    let mut flags=OpenFlags::SQLITE_OPEN_READ_WRITE;
    if !established {flags|=OpenFlags::SQLITE_OPEN_CREATE;}
    let mut db=Connection::open_with_flags(&path,flags).context("无法打开参与数据库，请检查或恢复备份")?;
    db.busy_timeout(Duration::from_secs(3))?;
    let fresh=version(&db)?==0 && !established;
    if fresh {
        let count:i64=db.query_row("SELECT count(*) FROM sqlite_master",[],|r|r.get(0))?;
        ensure!(count==0,"数据目录中存在未识别的数据库");
    }else{verify(&db)?;}
    let mode:String=db.query_row("PRAGMA journal_mode=WAL",[],|r|r.get(0))?;
    ensure!(mode=="wal","无法启用数据库 WAL 日志");
    db.execute_batch("PRAGMA synchronous=FULL;")?;
    if fresh {
        let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if version(&tx)?==0 {
            let legacy=crate::ledger::legacy(&dir.join("records.json"))?;
            tx.execute_batch(SCHEMA)?;
            for row in &legacy { write_row(&tx,row,true).context("迁移参与记录失败，请检查旧记录是否重复")?; }
            let imported=select_rows(&tx,"SELECT payload FROM lottery_records ORDER BY seq",[])?;
            ensure!(imported==legacy,"旧账本迁移核对失败");
        }
        verify(&tx)?;
        tx.commit()?;
    }
    if !established {store::atomic_write(&marker,b"1")?;}
    Ok(db)
}

fn read_only(dir:&Path)->Result<Connection>{
    let db=Connection::open_with_flags(dir.join("data.db"),OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(3))?;
    verify(&db)?;
    Ok(db)
}
// 使用新连接从磁盘检查版本和完整性，避免旧连接的页缓存掩盖损坏。
pub fn check_before_start(dir:&Path)->Result<()> {
    let db=read_only(dir)?;
    let check:String=db.query_row("PRAGMA quick_check(1)",[],|row|row.get(0))?;
    ensure!(check=="ok","参与数据库完整性校验失败，请检查备份");
    Ok(())
}
pub fn data_version(db:&Connection)->Result<i64> {
    Ok(db.query_row("PRAGMA data_version",[],|row|row.get(0))?)
}
#[cfg(test)]
thread_local! {static DECODED:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};}
fn select_rows(db:&Connection,sql:&str,args:impl rusqlite::Params)->Result<Vec<Record>> {
    let mut statement=db.prepare_cached(sql)?;
    let mut rows=statement.query(args)?;
    let mut result=Vec::new();
    while let Some(row)=rows.next()? {
        #[cfg(test)] DECODED.set(DECODED.get()+1);
        result.push(serde_json::from_str(row.get_ref(0)?.as_str()?).context("参与记录无法解析")?);
    }
    Ok(result)
}

// 对旧 JSON 的 u64 标识保留全部十进制位。时间索引饱和到 i64，原值随记录无损保留。
fn timestamp(time:u64)->i64 {time.min(i64::MAX as u64) as i64}
fn write_row(db:&Connection,row:&Record,import:bool)->Result<()> {
    const INSERT:&str="INSERT INTO lottery_records(uid,room,kind,lot,status,updated,ends,battery,payload) VALUES(?,?,?,?,?,?,?,?,?)";
    let sql=if import {INSERT.to_owned()} else {format!("{INSERT} ON CONFLICT(uid,room,kind,lot) DO UPDATE SET status=excluded.status,updated=excluded.updated,ends=excluded.ends,battery=excluded.battery,payload=excluded.payload")};
    let uid=row.uid.to_string();let room=row.room.to_string();let lot=row.id.to_string();
    db.prepare_cached(&sql)?.execute(params![uid,room,row.kind,lot,row.status,timestamp(row.updated),timestamp(row.end),personal_battery(row),serde_json::to_string(row)?])?;
    if !import && matches!(row.status.as_str(),"uncertain"|"joined"|"rejected"|"win"|"lose"|"result_unknown") {
        db.execute("INSERT INTO operation_logs VALUES(?,?,?,?,?,?)",params![timestamp(now()),uid,room,row.kind,lot,row.status])?;
    }
    Ok(())
}
fn personal_battery(row:&Record)->Option<u64>{
    if row.status!="win" || row.kind!="red" || row.info.prize_quality!=crate::lottery_info::PrizeQuality::Amount {return None;}
    // 兼容旧记录中由判奖模块生成的个人所得，不累计奖池、推断金额和亲密度。
    let value=row.detail.strip_prefix("本人获得 ")?.strip_suffix(" 电池，请核对官方到账记录")?;
    let (whole,part)=value.split_once('.').unwrap_or((value,""));
    let fraction=match part.len(){0=>0,1=>part.parse::<u64>().ok()?.checked_mul(10)?,2=>part.parse().ok()?,_=>return None};
    whole.parse::<u64>().ok()?.checked_mul(100)?.checked_add(fraction).filter(|&v|crate::lottery_info::battery_value(v)==format!("{value} 电池") && v<=i64::MAX as u64)
}
pub fn save(db:&mut Connection,rows:&[Record])->Result<()> {
    let tx=db.transaction()?;
    for row in rows {write_row(&tx,row,false)?;}
    tx.commit()?; Ok(())
}
pub fn lookup(db:&Connection,uid:u64,room:u64,kind:&str,id:u64)->Result<Option<Record>> {
    let row=select_rows(db,"SELECT payload FROM lottery_records WHERE uid=? AND room=? AND kind=? AND lot=?",params![uid.to_string(),room.to_string(),kind,id.to_string()])?.pop();
    if let Some(r)=&row {ensure!((r.uid,r.room,r.kind.as_str(),r.id)==(uid,room,kind,id),"账本索引身份不一致");}
    Ok(row)
}
pub fn working_set(db:&Connection,time:u64)->Result<(Vec<Record>,usize)>{
    let rows=select_rows(db,"SELECT payload FROM lottery_records WHERE seq IN (
        SELECT seq FROM (SELECT seq FROM lottery_records ORDER BY updated DESC,seq LIMIT 1000)
        UNION SELECT seq FROM lottery_records WHERE ends>? OR status IN ('joined','uncertain')
        OR (ends=0 AND status NOT IN ('win','lose','ended','result_unknown'))
    ) ORDER BY seq",[timestamp(time)])?;
    let count:usize=db.query_row("SELECT count(*) FROM lottery_records",[],|r|r.get(0))?;
    Ok((rows,count))
}
pub const MAX_RETENTION_DAYS:u64 = 3650;
pub fn maintenance(db:&mut Connection,history_days:u64,log_days:u64,time:u64)->Result<usize> {
    if history_days==0 && log_days==0 {return Ok(0);}
    let tx=db.transaction()?;
    let cutoff_for=|days:u64|timestamp(time.saturating_sub(days.saturating_mul(86400)));
    if log_days>0 {
        let cutoff=cutoff_for(log_days);
        tx.execute("DELETE FROM operation_logs WHERE at<?",[cutoff])?;
        tx.execute("DELETE FROM medal_tasks WHERE at<?",[cutoff])?;
    }
    let removed=if history_days>0 {
        let cutoff=cutoff_for(history_days);
        tx.execute("DELETE FROM lottery_records WHERE updated<?1 AND ends>0 AND ends<?1 AND status IN ('found','skipped','ended','lose','rejected','result_unknown')",[cutoff])?
    }else{0};
    tx.commit()?; Ok(removed)
}
pub fn medal(dir:&Path,uid:u64)->Result<Option<Vec<u8>>>{
    let db=open(dir)?;
    Ok(db.query_row("SELECT payload FROM medal_cache WHERE uid=?",[uid.to_string()],|row|row.get(0)).optional()?)
}
pub fn save_medal(dir:&Path,uid:u64,data:&[u8],batch:Option<(&str,String)>)->Result<()> {
    let mut db=open(dir)?;
    let tx=db.transaction()?;
    tx.execute("INSERT INTO medal_cache VALUES(?,?) ON CONFLICT(uid) DO UPDATE SET payload=excluded.payload",params![uid.to_string(),data])?;
    if let Some((action,stats))=batch {tx.execute("INSERT INTO medal_tasks VALUES(?,?,?,?)",params![now(),uid.to_string(),action,stats])?;}
    tx.commit()?;Ok(())
}
pub fn save_rooms(db:&mut Connection,rooms:&[crate::model::RoomSnapshot])->Result<()> {
    let tx=db.transaction()?;
    for room in rooms.iter().filter(|r|r.live.is_some()) {
        tx.execute("INSERT INTO rooms VALUES(?,?,?,?) ON CONFLICT(source) DO UPDATE SET room=excluded.room,name=excluded.name,title=excluded.title WHERE room<>excluded.room OR name<>excluded.name OR title<>excluded.title",params![room.source.to_string(),room.id.to_string(),room.name,room.title])?;
    }
    tx.commit()?;Ok(())
}
pub fn backup(dir:&Path)->Result<PathBuf>{
    let db=read_only(dir)?;
    let folder=dir.join("backups"); fs::create_dir_all(&folder)?;
    let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let output=folder.join(format!("data-{stamp}.db"));
    let temp=output.with_extension("partial");
    fs::File::create_new(&temp)?;
    db.backup(rusqlite::MAIN_DB,&temp,None)?;
    let check=Connection::open(&temp)?;
    verify(&check)?;
    let result:String=check.query_row("PRAGMA quick_check",[],|r|r.get(0))?;
    ensure!(result=="ok","备份完整性校验失败");
    check.execute_batch("PRAGMA journal_mode=DELETE;")?;
    drop(check);
    fs::rename(temp,&output)?;Ok(output)
}

#[derive(Default,Clone,Debug,PartialEq,Eq)]
pub struct Query {
    pub ended: bool,
    pub wins: bool,
    pub search: String,
    pub page: usize,
    pub limit: usize,
}
#[derive(Default)]
pub struct History {
    pub rows:Vec<Record>,
    pub total:usize,
    pub wins:usize,
    pub battery:u64,
    pub page:usize,
}
// 汇总与当前页共用只读快照。搜索仅匹配指定字段，用户输入不参与 SQL 拼接。
pub fn history(dir:&Path,query:&Query,time:u64)->Result<History> {
    let mut db=read_only(dir)?;
    let tx=db.transaction()?;
    let mut filter=String::from(" WHERE ?1>=0 AND ?2 IS NOT NULL");
    if query.wins {filter.push_str(" AND status='win'");}
    else if query.ended {filter.push_str(" AND (status IN ('win','lose','ended','result_unknown') OR (ends>0 AND ends<=?1) OR (ends=0 AND status IN ('joined','uncertain')))");}
    if !query.search.is_empty() {
        filter.push_str(" AND (room=?2 OR lot=?2 OR instr(json_extract(payload,'$.title'),?2)>0 OR instr(json_extract(payload,'$.info.host'),?2)>0 OR instr(json_extract(payload,'$.info.awards'),?2)>0 OR instr(json_extract(payload,'$.detail'),?2)>0)");
    }
    let time=timestamp(time);
    let (total,wins,battery):(usize,usize,u64)=tx.query_row(&format!("SELECT count(*),count(*) FILTER(WHERE status='win'),coalesce(sum(battery),0) FROM lottery_records{filter}"),params![time,query.search],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let limit=query.limit.clamp(1,1000);
    let page=query.page.min(total.saturating_sub(1)/limit);
    let rows=select_rows(&tx,&format!("SELECT payload FROM lottery_records{filter} ORDER BY updated DESC,seq LIMIT ?3 OFFSET ?4"),params![time,query.search,limit,page*limit])?;
    Ok(History{rows,total,wins,battery,page})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Ledger;
    use crate::model::{RoomSnapshot,View};
    use std::sync::{Arc,Mutex};

    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new()->Self {
            static SEQ:std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
            let id=SEQ.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
            let dir=std::env::temp_dir().join(format!("bili-sqlite-测试-{}-{}-{id}",std::process::id(),now()));
            fs::create_dir(&dir).unwrap();Self(dir)
        }
    }
    impl Drop for Sandbox {fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    fn row(id:u64,status:&str)->Record {
        Record{uid:u64::MAX,room:7,id,kind:"red".into(),title:"红包".into(),status:status.into(),updated:id,end:1,detail:String::new(),info:Default::default()}
    }
    #[test]fn import_is_atomic_once_only_and_missing_db_is_not_a_new_install()->Result<()>{
        let dir=Sandbox::new();let path=dir.0.join("records.json");
        fs::write(&path,"{")?;
        assert!(open(&dir.0).is_err());
        fs::write(&path,serde_json::to_vec(&[row(1,"joined"),row(1,"win")])?)?;
        assert!(open(&dir.0).is_err());
        assert!(!dir.0.join("sqlite-v1.ready").exists());
        let legacy=vec![row(1,"uncertain"),Record{uid:3,..row(1,"lose")}];
        let bytes=serde_json::to_vec(&legacy)?;fs::write(&path,&bytes)?;
        let mut ledger=Ledger::open(&dir.0)?;assert_eq!(ledger.rows,legacy);
        ledger.put(row(1,"win"))?;drop(ledger);
        assert_eq!(fs::read(&path)?,bytes);
        assert_eq!(Ledger::open(&dir.0)?.rows[0].status,"win");
        fs::rename(dir.0.join("data.db"),dir.0.join("saved.db"))?;
        assert!(Ledger::open(&dir.0).is_err());
        assert!(!dir.0.join("data.db").exists());Ok(())
    }
    #[test]
    fn startup_reuses_only_unchanged_rows_and_rejects_invalid_history()->Result<()> {
        let dir=Sandbox::new();
        let cfg=crate::model::Config::default();
        let mut db=open(&dir.0)?;
        let rows=(1..=2000).map(|id|Record{end:u64::MAX,..row(id,"found")}).collect::<Vec<_>>();
        save(&mut db,&rows)?;
        DECODED.set(0);
        let recovered=Ledger::prepare(&dir.0,&cfg,None,false)?;
        let ready=Ledger::prepare(&dir.0,&cfg,Some(recovered),true)?;
        assert_eq!(DECODED.get(),2000);
        assert_eq!(ready.rows,rows);
        save(&mut db,&[Record{end:u64::MAX,..row(1,"uncertain")}])?;
        let fresh=Ledger::prepare(&dir.0,&cfg,Some(ready),true)?;
        assert_eq!(fresh.rows[0].status,"uncertain");
        assert_eq!(DECODED.get(),4000);
        db.execute("UPDATE lottery_records SET payload='{}' WHERE seq=1",[])?;
        assert!(Ledger::prepare(&dir.0,&cfg,Some(fresh),true).is_err());
        Ok(())
    }
    #[test]
    fn two_durable_transitions_only_touch_one_row_each()->Result<()> {
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let rows=(1..=2000).map(|id|Record{end:u64::MAX,..row(id,"found")}).collect::<Vec<_>>();
        save(&mut db,&rows)?;
        db.execute_batch("CREATE TABLE writes(lot TEXT,bytes INTEGER);
            CREATE TRIGGER measure AFTER UPDATE ON lottery_records BEGIN
            INSERT INTO writes VALUES(new.lot,length(CAST(new.payload AS BLOB))); END;")?;
        let mut ledger=Ledger::open(&dir.0)?;
        let mut bytes=0;
        for (i,status) in ["uncertain","joined"].into_iter().enumerate() {
            let before=data_version(&db)?;
            ledger.put(Record{status:status.into(),..rows[0].clone()})?;
            assert_ne!(data_version(&db)?,before);
            drop(ledger);
            ledger=Ledger::open(&dir.0)?;
            let saved=ledger.find(u64::MAX,7,"red",1).unwrap();
            assert_eq!(saved.status,status);
            bytes+=serde_json::to_vec(saved)?.len();
            let actual:(usize,usize,usize)=db.query_row("SELECT count(*),sum(bytes),sum(lot!='1') FROM writes",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            assert_eq!(actual,(i+1,bytes,0));
        }
        eprintln!("2000 rows: 2 commits, {bytes} bytes of updated payload");
        Ok(())
    }
    #[test]fn large_history_keeps_old_keys_and_pending_outside_the_latest_page()->Result<()> {
        let dir=Sandbox::new();let mut db=open(&dir.0)?;
        let mut rows=(1..=5100).map(|id|row(id,"ended")).collect::<Vec<_>>();
        rows[0]=row(1,"lose");rows[1]=row(2,"uncertain");rows[2]=Record{end:u64::MAX,..row(3,"found")};
        save(&mut db,&rows)?;
        let mut ledger=Ledger::open(&dir.0)?;
        assert_eq!(ledger.rows.len(),1002);
        assert!(ledger.find(u64::MAX,7,"red",1).is_none());
        assert_eq!(ledger.lookup(u64::MAX,7,"red",1)?.unwrap().status,"lose");
        let view=Arc::new(Mutex::new(View::default()));ledger.attach_view(view.clone());
        ledger.put(row(1,"win"))?;
        assert_eq!(view.lock().unwrap().record_total,5100);
        ledger.put(row(5101,"ended"))?;
        assert_eq!(view.lock().unwrap().record_total,5101);
        let query=Query{limit:100,page:51,..Default::default()};
        let page=history(&dir.0,&query,now())?;
        assert_eq!((page.total,page.rows.len(),page.wins),(5101,1,1));
        assert_eq!(page.rows[0].id,2);
        let page=history(&dir.0,&Query{ended:true,..query},now())?;
        assert_eq!((page.total,page.page,page.rows.len()),(5100,50,100));Ok(())
    }
    #[test]fn rollback_keeps_view_and_backup_captures_committed_wal()->Result<()> {
        let dir=Sandbox::new();let db=open(&dir.0)?;
        let mut ledger=Ledger::open(&dir.0)?;let view=Arc::new(Mutex::new(View::default()));ledger.attach_view(view.clone());
        ledger.put(row(1,"uncertain"))?;
        db.execute_batch("CREATE TRIGGER reject_event BEFORE INSERT ON operation_logs BEGIN SELECT raise(ABORT,'failure'); END;")?;
        assert!(ledger.put(row(1,"joined")).is_err());
        assert_eq!(view.lock().unwrap().records[0].status,"uncertain");
        assert_eq!(Ledger::open(&dir.0)?.rows[0].status,"uncertain");
        db.execute_batch("DROP TRIGGER reject_event;")?;
        let saved=backup(&dir.0)?;
        ledger.put(row(1,"win"))?;
        let restored=Connection::open(saved)?;
        assert_eq!(lookup(&restored,u64::MAX,7,"red",1)?.unwrap().status,"uncertain");
        assert_eq!(lookup(&db,u64::MAX,7,"red",1)?.unwrap().status,"win");Ok(())
    }
    #[test]fn filters_and_retention_exclude_pool_and_preserve_unsettled_rows()->Result<()> {
        let dir=Sandbox::new();let mut db=open(&dir.0)?;
        let mut win=row(1,"win");win.info.host="测试主播".into();win.info.total_price=Some(90000);
        win.detail="本人获得 6.05 电池，请核对官方到账记录".into();
        win.info.prize_quality=crate::lottery_info::PrizeQuality::Amount;
        let mut inferred=win.clone();inferred.id=2;inferred.info.prize_quality=crate::lottery_info::PrizeQuality::InferredBattery;
        save(&mut db,&[win,inferred,row(3,"ended"),row(4,"joined"),row(5,"uncertain"),Record{end:0,..row(6,"ended")}])?;
        let query=Query{limit:10,wins:true,search:"测试".into(),..Default::default()};
        let page=history(&dir.0,&query,now())?;
        assert_eq!((page.total,page.wins,page.battery),(2,2,605));
        assert_eq!(history(&dir.0,&Query{search:"%".into(),..query},now())?.total,0);
        maintenance(&mut db,0,30,now())?;assert_eq!(working_set(&db,now())?.1,6);
        maintenance(&mut db,90,30,now())?;assert_eq!(working_set(&db,now())?.1,5);
        assert!(lookup(&db,u64::MAX,7,"red",3)?.is_none());Ok(())
    }
    #[test]
    fn log_retention_is_independent_from_history_and_keeps_exact_cutoff() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let time = 100 * 86400;
        let cutoff = time - 7 * 86400;
        save(&mut db, &[row(1, "ended"), row(2, "win")])?;
        save_medal(&dir.0, 7, b"{}", None)?;
        for at in [cutoff - 1, cutoff, cutoff + 1] {
            db.execute("INSERT INTO operation_logs VALUES(?,'7','1','red','1','joined')", [at])?;
            db.execute("INSERT INTO medal_tasks VALUES(?,'7','刷新','{}')", [at])?;
        }
        let counts = |db: &Connection| db.query_row(
            "SELECT (SELECT count(*) FROM operation_logs), (SELECT count(*) FROM medal_tasks), (SELECT count(*) FROM lottery_records)",
            [], |r| Ok((r.get::<_,usize>(0)?,r.get::<_,usize>(1)?,r.get::<_,usize>(2)?)));
        maintenance(&mut db, 0, 0, time)?;
        assert_eq!(counts(&db)?, (4,3,2));
        maintenance(&mut db, 0, 7, time)?;
        assert_eq!(counts(&db)?, (3,2,2));
        for sql in ["SELECT min(at) FROM operation_logs", "SELECT min(at) FROM medal_tasks"] {
            assert_eq!(db.query_row(sql, [], |r| r.get::<_,u64>(0))?, cutoff);
        }
        assert!(lookup(&db, u64::MAX, 7, "red", 1)?.is_some());
        maintenance(&mut db, 1, 0, time + 86400 * 60)?;
        assert_eq!(counts(&db)?, (3,2,1));
        assert_eq!(lookup(&db, u64::MAX, 7, "red", 2)?.unwrap().status, "win");
        assert_eq!(medal(&dir.0, 7)?.unwrap(), b"{}");
        Ok(())
    }
    #[test]fn room_and_medal_data_are_separate_from_live_state()->Result<()> {
        let dir=Sandbox::new();let mut db=open(&dir.0)?;
        let mut room=RoomSnapshot{source:3,id:10,name:"主播".into(),..Default::default()};
        save_rooms(&mut db,&[room.clone()])?;
        assert_eq!(db.query_row("SELECT count(*) FROM rooms",[],|r|r.get::<_,usize>(0))?,0);
        room.live=Some(1);save_rooms(&mut db,&[room.clone()])?;
        room.title="新标题".into();save_rooms(&mut db,&[room])?;
        assert_eq!(db.query_row("SELECT title FROM rooms",[],|r|r.get::<_,String>(0))?,"新标题");
        save_medal(&dir.0,7,b"{}",Some(("刷新","{}".into())))?;
        assert!(medal(&dir.0,8)?.is_none());assert_eq!(medal(&dir.0,7)?.unwrap(),b"{}");
        assert_eq!(db.query_row("SELECT count(*) FROM medal_tasks",[],|r|r.get::<_,usize>(0))?,1);Ok(())
    }
}
