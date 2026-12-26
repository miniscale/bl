//! 参与账本、房间资料和勋章缓存共用主库。工作台的历史日志由独立的日志库管理。
//! 旧版 JSON 仅在初始化空库时导入。迁移标记存在后，缺库按异常处理，防止旧记录取代新账本。
use crate::{model::now, record::{Record, AWAITING_STATUSES, HINT_RETENTION_SECONDS, HINT_STATUSES, PRUNABLE_STATUSES, RECENT_RECORDS, SUBMITTED_STATUSES, TERMINAL_STATUSES}, store};
#[cfg(test)]
use crate::lottery_info::LotteryInfo;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, params_from_iter, types::Value, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::{fs, io::{BufWriter, Write}, path::{Path,PathBuf},time::Duration};

#[path = "database_claims.rs"]
pub(crate) mod claims;
#[path = "database_trends.rs"]
pub(crate) mod trends;
#[path = "database_room_stats.rs"]
pub(crate) mod room_stats;
#[path = "database_backups.rs"]
pub(crate) mod backups;
#[path = "database_sync.rs"]
pub(crate) mod sync;

// 索引列供筛选、统计和防重使用，完整记录保存在 payload 中。两者由 write_row 同步更新。
// 历史检索投影另存于 lottery_search（由其触发器维护 FTS5 trigram 索引），只由写入事务更新。
// 同秒更新的记录按首次写入的序号排序，翻页时无需依赖数据库的默认返回顺序。
// 编译期片段让完整 SCHEMA 和分阶段迁移共用唯一 DDL，并保留子模块使用的 &str 接口。
// 新库在首次导入前建好触发器；旧库先回填投影，再建 FTS/触发器并单独 rebuild。
macro_rules! search_tables_sql { () => { "
CREATE TABLE IF NOT EXISTS lottery_search(
  seq INTEGER PRIMARY KEY, room TEXT NOT NULL, lot TEXT NOT NULL,
  title TEXT NOT NULL, host TEXT NOT NULL, awards TEXT NOT NULL, detail TEXT NOT NULL, derived TEXT NOT NULL,
  kind TEXT NOT NULL, status TEXT NOT NULL, updated INTEGER NOT NULL, ends INTEGER NOT NULL,
  battery INTEGER, legacy INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS search_recent ON lottery_search(updated DESC,seq);
CREATE INDEX IF NOT EXISTS search_status ON lottery_search(status,updated DESC,seq);
CREATE INDEX IF NOT EXISTS search_end ON lottery_search(ends);
CREATE TABLE IF NOT EXISTS lottery_search_grams(gram TEXT NOT NULL,seq INTEGER NOT NULL,
  PRIMARY KEY(gram,seq)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS search_grams_seq ON lottery_search_grams(seq);" }; }
macro_rules! search_index_sql { () => { "
CREATE VIRTUAL TABLE IF NOT EXISTS lottery_search_fts USING fts5(
  room,lot,title,host,awards,detail,derived,
  content='lottery_search',content_rowid='seq',tokenize='trigram');
CREATE TRIGGER IF NOT EXISTS lottery_search_ai AFTER INSERT ON lottery_search BEGIN
  INSERT INTO lottery_search_fts(rowid,room,lot,title,host,awards,detail,derived)
    VALUES(new.seq,new.room,new.lot,new.title,new.host,new.awards,new.detail,new.derived);
END;
CREATE TRIGGER IF NOT EXISTS lottery_search_ad AFTER DELETE ON lottery_search BEGIN
  INSERT INTO lottery_search_fts(lottery_search_fts,rowid,room,lot,title,host,awards,detail,derived)
    VALUES('delete',old.seq,old.room,old.lot,old.title,old.host,old.awards,old.detail,old.derived);
END;
CREATE TRIGGER IF NOT EXISTS lottery_search_au AFTER UPDATE ON lottery_search BEGIN
  INSERT INTO lottery_search_fts(lottery_search_fts,rowid,room,lot,title,host,awards,detail,derived)
    VALUES('delete',old.seq,old.room,old.lot,old.title,old.host,old.awards,old.detail,old.derived);
  INSERT INTO lottery_search_fts(rowid,room,lot,title,host,awards,detail,derived)
    VALUES(new.seq,new.room,new.lot,new.title,new.host,new.awards,new.detail,new.derived);
END;
CREATE TRIGGER IF NOT EXISTS lottery_records_search_cleanup AFTER DELETE ON lottery_records BEGIN
  DELETE FROM lottery_search WHERE seq=old.seq;
  DELETE FROM lottery_search_grams WHERE seq=old.seq;
END;
CREATE TABLE IF NOT EXISTS lottery_search_meta(version INTEGER PRIMARY KEY);
INSERT OR IGNORE INTO lottery_search_meta VALUES(2);" }; }
const SEARCH_TABLES: &str = search_tables_sql!();
const SEARCH_INDEX: &str = search_index_sql!();
// 早期 v1 副本可能缺少这些附表；新建与可写打开共用定义，预览不改源库。
macro_rules! room_medal_tables_sql { () => { "
CREATE TABLE IF NOT EXISTS medal_cache(uid TEXT PRIMARY KEY, payload BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS medal_tasks(at INTEGER NOT NULL, uid TEXT NOT NULL, action TEXT NOT NULL, stats TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS rooms(source TEXT PRIMARY KEY, room TEXT NOT NULL, name TEXT NOT NULL, title TEXT NOT NULL);" }; }
const SCHEMA: &str = concat!("
CREATE TABLE lottery_records(
  seq INTEGER PRIMARY KEY, uid TEXT NOT NULL, room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL,
  status TEXT NOT NULL, updated INTEGER NOT NULL, ends INTEGER NOT NULL, battery INTEGER,
  legacy INTEGER NOT NULL DEFAULT 0, payload TEXT NOT NULL CHECK(json_valid(payload)), UNIQUE(uid,room,kind,lot));
CREATE INDEX recent ON lottery_records(updated DESC, seq);
CREATE INDEX by_status ON lottery_records(status,updated DESC,seq);
CREATE INDEX by_end ON lottery_records(ends);",
room_medal_tables_sql!(), "
CREATE TABLE operation_logs(at INTEGER NOT NULL, uid TEXT NOT NULL, room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL, status TEXT NOT NULL);
CREATE INDEX log_age ON operation_logs(at);",
search_tables_sql!(), search_index_sql!(), "
PRAGMA application_id=1112298066;
PRAGMA user_version=1;");

// 主库结构版本与检索投影版本分别维护，前者由 SQLite 的 user_version 保存。
fn version(db:&Connection)->Result<i64>{
    Ok(db.query_row("PRAGMA user_version",[],|r| r.get(0))?)
}
// 先核对应用标识和结构版本，拒绝把其他 SQLite 文件当成当前账本。
fn verify(db:&Connection)->Result<()> {
    let app:i64=db.query_row("PRAGMA application_id",[],|r|r.get(0))?;
    ensure!(version(db)?==1 && app==1112298066,"数据库版本或来源不匹配，请检查数据目录和软件版本");
    Ok(())
}
/// 投影版本表不存在视为尚未迁移；不在此处创建表或初始化主库。
fn history_search_version(db:&Connection)->Result<i64> {
    let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lottery_search_meta')",[],|r|r.get(0))?;
    if !exists {return Ok(0);}
    Ok(db.query_row("SELECT coalesce(max(version),0) FROM lottery_search_meta",[],|r|r.get(0))?)
}
// 旧库无需重建检索投影；补齐排序索引即可。只读旧库也可按同一表达式查询。
const DRAW_INDEXES: &str = "
CREATE INDEX IF NOT EXISTS search_draw ON lottery_search(coalesce(nullif(ends,0),updated) DESC,updated DESC,seq);
CREATE INDEX IF NOT EXISTS search_status_draw ON lottery_search(status,coalesce(nullif(ends,0),updated) DESC,updated DESC,seq);";

/// 为已有第一版主库建立检索投影。
/// 结构变更、回填、FTS 索引与版本标记同时提交或回滚。
fn ensure_history_search(db: &mut Connection) -> Result<()> {
    if history_search_version(db)? == 2 {
        db.execute_batch(DRAW_INDEXES)?;
        return Ok(());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match history_search_version(&tx)? {
        2 => {
            tx.execute_batch(DRAW_INDEXES)?;
            tx.commit()?;
            return Ok(());
        }
        0 | 1 => {}
        other => anyhow::bail!("历史检索索引版本不匹配：{other}"),
    }
    let previous_version = history_search_version(&tx)?;
    tx.execute_batch(SEARCH_TABLES)?;
    tx.execute_batch(DRAW_INDEXES)?;
    if previous_version == 1 {
        // v1 已有 FTS 投影；只补充一/二标量 posting，保留旧 FTS 内容与原始投影。
        tx.execute_batch("DROP TRIGGER IF EXISTS lottery_records_search_cleanup;
            CREATE TRIGGER lottery_records_search_cleanup AFTER DELETE ON lottery_records BEGIN
                DELETE FROM lottery_search WHERE seq=old.seq;
                DELETE FROM lottery_search_grams WHERE seq=old.seq;
            END;")?;
        let mut after:Option<i64>=None;
        loop {
            let rows:Vec<(i64,[String;7])>={
                let mut stmt=tx.prepare("SELECT seq,room,lot,title,host,awards,detail,derived FROM lottery_search
                    WHERE seq>coalesce(?1,-9223372036854775808) ORDER BY seq LIMIT 512")?;
                let rows=stmt.query_map([after],|row|Ok((row.get(0)?,[row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?])))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let Some((last,_))=rows.last() else {break;};
            for (seq,fields) in &rows { save_search_grams(&tx,*seq,fields.iter().map(String::as_str))?; }
            after=Some(*last);
        }
        tx.execute_batch("DELETE FROM lottery_search_meta; INSERT INTO lottery_search_meta VALUES(2);")?;
        tx.commit()?;
        return Ok(());
    }
    let existing:Vec<String>={
        let mut stmt=tx.prepare("PRAGMA table_info(lottery_records)")?;
        let rows=stmt.query_map([],|row|row.get(1))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    // 旧 search_* 列已有则原样保留；检索只使用独立投影，不再给旧库新增闲置列。
    if !existing.iter().any(|column|column=="legacy") {
        tx.execute_batch("ALTER TABLE lottery_records ADD COLUMN legacy INTEGER NOT NULL DEFAULT 0")?;
    }
    // 按递增序号分批解码，每批最多五百一十二条；全程仍处于同一写事务，不会发布半成品。
    let mut after:Option<i64>=None;
    loop {
        let batch:Vec<(i64,Record)>={
            let mut stmt=tx.prepare("SELECT seq,payload FROM lottery_records
                WHERE seq>coalesce(?1,-9223372036854775808) ORDER BY seq LIMIT 512")?;
            let mut rows=stmt.query([after])?;
            let mut batch=Vec::with_capacity(512);
            while let Some(row)=rows.next()? {
                let seq:i64=row.get(0)?;
                let payload:String=row.get(1)?;
                batch.push((seq,serde_json::from_str(&payload).context("重建历史检索索引时参与记录无法解析")?));
            }
            batch
        };
        let Some((last,_))=batch.last() else {break;};
        for (seq,row) in &batch {
            let battery=personal_battery(row);
            let legacy=battery.is_some() && row.info.personal_amount.is_none();
            tx.prepare_cached("UPDATE lottery_records SET legacy=? WHERE seq=?")?.execute(params![legacy,seq])?;
            let (room,lot)=(row.room.to_string(),row.id.to_string());
            let fields=SearchProjection::new(row,&room,&lot,battery,legacy,timestamp(row.updated),timestamp(row.end));
            save_projection(&tx,*seq,&fields)?;
        }
        after=Some(*last);
    }
    tx.execute_batch(SEARCH_INDEX)?;
    tx.execute_batch("INSERT INTO lottery_search_fts(lottery_search_fts) VALUES('rebuild');")?;
    tx.execute_batch("DELETE FROM lottery_search_meta; INSERT INTO lottery_search_meta VALUES(2);")?;
    tx.commit()?;
    Ok(())
}
fn main_database_path(dir:&Path)->PathBuf { dir.join("data.db") }
// 仅迁移旧账本时使用。只有文件不存在才按空历史处理，读取失败、超限或解析失败都要中止迁移。
fn read_legacy_records(path:&Path)->Result<Vec<Record>> {
    let Some(data)=store::read_limited(path,16*1024*1024).context("读取旧参与记录失败")? else{return Ok(Vec::new());};
    serde_json::from_slice(&data).map_err(|_|anyhow::anyhow!("旧参与记录损坏，已停止迁移，请先备份修复"))
}
fn open_database(path:&Path, create:bool)->Result<Connection> {
    let mut flags=OpenFlags::SQLITE_OPEN_READ_WRITE;
    if create {flags|=OpenFlags::SQLITE_OPEN_CREATE;}
    Connection::open_with_flags(path,flags).context("无法打开参与数据库，请检查或恢复备份")
}
// 写连接必须成功启用 WAL，并要求 FULL 同步；失败时不降级为较弱的提交策略。
fn configure_database(db:&Connection)->Result<()> {
    let mode:String=db.query_row("PRAGMA journal_mode=WAL",[],|r|r.get(0))?;
    ensure!(mode=="wal","无法启用数据库 WAL 日志");
    db.execute_batch("PRAGMA synchronous=FULL;")?;
    Ok(())
}
fn ensure_follow_tables(db:&Connection)->Result<()> {
    // 独立于历史记录保留期。每个账号和目标只保留最晚一场活动的结束时间。
    db.execute_batch("CREATE TABLE IF NOT EXISTS lottery_follows(
        uid TEXT NOT NULL, target TEXT NOT NULL, created INTEGER NOT NULL,
        ends INTEGER NOT NULL, retry_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(uid,target));
        CREATE TABLE IF NOT EXISTS follow_extensions(uid TEXT NOT NULL,target TEXT NOT NULL,
        ends INTEGER NOT NULL,PRIMARY KEY(uid,target));
        CREATE TABLE IF NOT EXISTS follow_reviews(uid TEXT NOT NULL,target TEXT NOT NULL,room TEXT NOT NULL,
        kind TEXT NOT NULL,lot TEXT NOT NULL,created INTEGER NOT NULL,PRIMARY KEY(uid,target));")?;
    Ok(())
}
// History retention is local-only, but its tombstones survive sync and backup merges.
fn ensure_history_suppressions(db:&Connection)->Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS history_suppressions(
        uid TEXT NOT NULL, room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL,
        PRIMARY KEY(uid,room,kind,lot)) WITHOUT ROWID;")?;
    Ok(())
}
// 可选附表沿用第一版主库；每个主播只保留最近一次开播/下播本机观测时间，CREATE 本身原子，旧记录和已有备份无需重写。
fn ensure_stream_times(db:&Connection)->Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS stream_times(
        anchor TEXT PRIMARY KEY, last_live INTEGER, last_offline INTEGER);")?;
    Ok(())
}
// 首次升级只建空表。旧 stream_times 没有房间和观测序列，不能反推场次历史。
fn ensure_stream_events(db:&Connection)->Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS stream_events(
        seq INTEGER PRIMARY KEY, anchor TEXT NOT NULL, room TEXT NOT NULL,
        live INTEGER NOT NULL CHECK(live IN (0,1)), observed_at INTEGER NOT NULL CHECK(observed_at>0));
        CREATE INDEX IF NOT EXISTS stream_events_identity ON stream_events(anchor,room,observed_at DESC,seq DESC);
        CREATE INDEX IF NOT EXISTS stream_events_room ON stream_events(room,observed_at DESC,seq DESC);")?;
    Ok(())
}
// 既有写库统一设置三秒忙等待，校验身份后再补齐检索和关注任务附表。
fn prepare_existing(db:&mut Connection)->Result<()> {
    db.busy_timeout(Duration::from_secs(3))?;
    verify(db)?;
    configure_database(db)?;
    ensure_history_search(db)?;
    db.execute_batch(room_medal_tables_sql!())?;
    ensure_follow_tables(db)?;
    ensure_history_suppressions(db)?;
    ensure_stream_times(db)?;
    ensure_stream_events(db)?;
    sync::ensure_key_indexes(db)?;
    Ok(())
}
/// 打开已有主库并完成校验、写入参数及检索/关注表准备；绝不创建新库或初始化标记。
pub(crate) fn open_existing(dir:&Path)->Result<Connection> {
    let mut db=open_database(&main_database_path(dir),false)?;
    prepare_existing(&mut db)?;
    Ok(db)
}
// 只有无迁移标记、版本为零且没有任何模式对象的库才允许初始化；标记存在时绝不重建缺库。
pub fn open(dir:&Path)->Result<Connection>{
    fs::create_dir_all(dir)?;
    let path=main_database_path(dir);
    let marker=dir.join("sqlite-v1.ready");
    if marker.try_exists()? {return open_existing(dir);}
    let mut db=open_database(&path,true)?;
    db.busy_timeout(Duration::from_secs(3))?;
    if version(&db)?!=0 {
        prepare_existing(&mut db)?;
        // 提交后若写标记失败，下次打开可识别已建好的库并补写标记。
        store::atomic_write(&marker,b"1")?;
        return Ok(db);
    }
    let count:i64=db.query_row("SELECT count(*) FROM sqlite_master",[],|r|r.get(0))?;
    ensure!(count==0,"数据目录中存在未识别的数据库");
    configure_database(&db)?;
    // 取得写锁后复查版本。建表、逐条导入及按原顺序读回比对在同一事务内完成。
    // 若另一个连接已完成初始化，直接核验它提交的版本，避免重复导入。
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if version(&tx)?==0 {
        let legacy=read_legacy_records(&dir.join("records.json"))?;
        tx.execute_batch(SCHEMA)?;
        for row in &legacy { write_row(&tx,row,true).context("迁移参与记录失败，请检查旧记录是否重复")?; }
        let imported=select_rows(&tx,"SELECT payload FROM lottery_records ORDER BY seq",[])?;
        ensure!(imported==legacy,"旧账本迁移核对失败");
    }
    verify(&tx)?;
    tx.commit()?;
    ensure_history_search(&mut db)?;
    ensure_follow_tables(&db)?;
    ensure_history_suppressions(&db)?;
    ensure_stream_times(&db)?;
    ensure_stream_events(&db)?;
    // 最后发布标记。提交后若写标记失败，下次打开仍可识别已建好的库并补写标记。
    store::atomic_write(&marker,b"1")?;
    Ok(db)
}

// 人工核对记录与可执行任务分表。仅确认成功的关注可以创建任务，补齐条件只续期。
pub(crate) fn track_follow(db:&Connection,uid:u64,target:u64,end:u64,created:Option<u64>)->Result<()> {
    let (uid,target)=(uid.to_string(),target.to_string());
    if let Some(created)=created {
        db.execute("INSERT INTO lottery_follows(uid,target,created,ends) VALUES(?,?,?,?)
            ON CONFLICT(uid,target) DO UPDATE SET created=excluded.created,ends=max(ends,excluded.ends),retry_at=0",
            params![uid,target,created,end])?;
    } else {
        // 先独立提交延期意图。即使下一步失败或进程中断，旧期限也不再可执行。
        // 重新发现时按未完成延期中的最大时间补写，较早场次不能解除较晚场次的保护。
        let pending=db.prepare_cached("INSERT INTO follow_extensions(uid,target,ends)
            SELECT uid,target,? FROM lottery_follows WHERE uid=? AND target=? AND ends<?
            ON CONFLICT(uid,target) DO UPDATE SET ends=max(ends,excluded.ends)")
            .and_then(|mut stmt|stmt.execute(params![end,uid,target,end]));
        let changed=match pending {
            Ok(count)=>count,
            Err(error)=>{
                // 若仅意图表不可写，撤销旧任务，保留关注供用户核对。
                db.execute("DELETE FROM lottery_follows WHERE uid=? AND target=? AND ends<?",params![uid,target,end])
                    .with_context(||format!("延期意图保存失败（{error}），旧任务也无法撤销，重启前请手动核对"))?;
                return Err(error).context("延期意图保存失败，已撤销旧取关任务");
            }
        };
        if changed==0 {return Ok(());}
        let tx=db.unchecked_transaction()?;
        let changed=tx.execute("UPDATE lottery_follows SET ends=max(ends,
            (SELECT ends FROM follow_extensions WHERE uid=?1 AND target=?2)) WHERE uid=?1 AND target=?2",
            params![uid,target])?;
        ensure!(changed==1,"延期任务未更新");
        tx.execute("DELETE FROM follow_extensions WHERE uid=? AND target=?",params![uid,target])?;
        tx.commit()?;
    }
    Ok(())
}
pub(crate) fn due_follow(db:&Connection,uid:u64,time:u64)->Result<Option<(u64,u64)>> {
    due_follow_unless(db,uid,time,|_|false)
}
// 按结束时间查找当前账号可执行的取关任务；延期、人工核对与调用方阻挡项均不得执行。
pub(crate) fn due_follow_unless(db:&Connection,uid:u64,time:u64,blocked:impl Fn(u64)->bool)->Result<Option<(u64,u64)>> {
    let mut stmt=db.prepare_cached("SELECT target,created FROM lottery_follows f WHERE uid=? AND ends<=? AND retry_at<=?
        AND NOT EXISTS(SELECT 1 FROM follow_extensions e WHERE e.uid=f.uid AND e.target=f.target)
        AND NOT EXISTS(SELECT 1 FROM follow_reviews r WHERE r.uid=f.uid AND r.target=f.target)
        ORDER BY ends")?;
    let mut rows=stmt.query(params![uid.to_string(),time,time])?;
    while let Some(row)=rows.next()? {
        let target=row.get::<_,String>(0)?.parse()?;
        if !blocked(target) {return Ok(Some((target,row.get(1)?)));}
    }
    Ok(None)
}
// 完成任务时在同一事务中移除主任务和延期意图，避免遗留意图阻止后续任务。
pub(crate) fn finish_follow(db:&Connection,uid:u64,target:u64)->Result<()> {
    let tx=db.unchecked_transaction()?;
    tx.execute("DELETE FROM lottery_follows WHERE uid=? AND target=?",[uid.to_string(),target.to_string()])?;
    tx.execute("DELETE FROM follow_extensions WHERE uid=? AND target=?",[uid.to_string(),target.to_string()])?;
    tx.commit()?;
    Ok(())
}
// time 为下次可重试的 Unix 秒，不是相对等待时长。
pub(crate) fn retry_follow(db:&Connection,uid:u64,target:u64,time:u64)->Result<()> {
    db.execute("UPDATE lottery_follows SET retry_at=? WHERE uid=? AND target=?",params![time,uid.to_string(),target.to_string()])?;
    Ok(())
}
// 关注结果不确定时记入人工核对表，保留活动身份与发生时间，阻止自动取关误判。
pub(crate) fn review_follow(db:&Connection,key:&(u64,u64,String,u64),target:u64,created:u64)->Result<()> {
    let inserted=db.execute("INSERT INTO follow_reviews(uid,target,room,kind,lot,created) VALUES(?,?,?,?,?,?)",
        params![key.0.to_string(),target.to_string(),key.1.to_string(),key.2,key.3.to_string(),created])?;
    ensure!(inserted==1,"关注核对项未保存");
    Ok(())
}
pub(crate) fn follow_reviews(db:&Connection,uid:u64)->Result<Vec<u64>> {
    let mut stmt=db.prepare("SELECT target FROM follow_reviews WHERE uid=? ORDER BY created")?;
    let mut targets=Vec::new();
    for target in stmt.query_map([uid.to_string()],|r|r.get::<_,String>(0))? {targets.push(target?.parse()?);}
    Ok(targets)
}
// 只解除人工核对阻挡，不在这里改变实际关注状态或删除取关任务。
pub(crate) fn resolve_follow(db:&Connection,uid:u64,target:u64)->Result<()> {
    db.execute("DELETE FROM follow_reviews WHERE uid=? AND target=?",[uid.to_string(),target.to_string()])?;
    Ok(())
}
// 查询专用连接不创建缺库、不做迁移；调用者须使用已准备好的同版本主库。
pub(crate) fn read_only(dir:&Path)->Result<Connection>{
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
/// 只在同一连接上前后比较，用于发现其他连接提交的更改。当前连接自己的提交不会改变此值。
pub fn data_version(db:&Connection)->Result<i64> {
    Ok(db.query_row("PRAGMA data_version",[],|row|row.get(0))?)
}
#[cfg(test)]
thread_local! {
    static DECODED:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};
    static ROW_QUERIES:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};
    static ROW_STEPS:std::cell::Cell<i64>=const {std::cell::Cell::new(0)};
    static HOST_QUERIES:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};
    static PRUNE_TABLE_QUERIES:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};
}
fn select_rows(db:&Connection,sql:&str,args:impl rusqlite::Params)->Result<Vec<Record>> {
    select_records(db,sql,args,|_| Ok(()))
}
// 只有已命中的分页行才解码完整记录，observe 可同步收集索引游标，解码错误直接上抛。
fn select_records(
    db: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
    mut observe: impl FnMut(&rusqlite::Row<'_>) -> Result<()>,
) -> Result<Vec<Record>> {
    #[cfg(test)] ROW_QUERIES.set(ROW_QUERIES.get()+1);
    let mut statement=db.prepare_cached(sql)?;
    let mut rows=statement.query(args)?;
    let mut result=Vec::new();
    while let Some(row)=rows.next()? {
        observe(row)?;
        #[cfg(test)] DECODED.set(DECODED.get()+1);
        result.push(serde_json::from_str(row.get_ref(0)?.as_str()?).context("参与记录无法解析")?);
    }
    #[cfg(test)] {
        drop(rows);
        ROW_STEPS.set(ROW_STEPS.get() + i64::from(statement.reset_status(rusqlite::StatementStatus::VmStep)));
    }
    Ok(result)
}

// SQLite 整数有符号，超出上限的时间只在索引列中截到最大值，完整记录保留原值。
fn timestamp(time:u64)->i64 {time.min(i64::MAX as u64) as i64}
// 规范化历史检索投影只保存查询条件、排序和汇总所需字段，不复制完整 payload。
// 分页只对命中并选中的行回主表读取 payload；文本匹配与旧实现一样区分大小写。
struct SearchProjection<'a> {
    room:&'a str, lot:&'a str, title:&'a str, host:&'a str, awards:&'a str,
    detail:&'a str, derived:&'a str, kind:&'a str, status:&'a str,
    updated:i64, ends:i64, battery:Option<u64>, legacy:i64,
}
impl<'a> SearchProjection<'a> {
    fn new(row:&'a Record, room:&'a str, lot:&'a str, battery:Option<u64>, legacy:bool, updated:i64, ends:i64)->Self {
        let derived=if row.kind=="red" {row.info.derived_red_title(&row.title).unwrap_or("")} else {""};
        Self { room, lot, title:&row.title, host:&row.info.host, awards:&row.info.awards,
            detail:&row.detail, derived, kind:&row.kind, status:&row.status,
            updated, ends, battery, legacy:i64::from(legacy) }
    }
}
// 投影内容未变时跳过 UPDATE，避免触发 FTS 删除重建；NULL 电池列使用 IS NOT 比较。
fn save_projection(db:&Connection,seq:i64,p:&SearchProjection<'_>)->Result<()> {
    let changed=db.prepare_cached("INSERT INTO lottery_search(seq,room,lot,title,host,awards,detail,derived,
        kind,status,updated,ends,battery,legacy) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(seq) DO UPDATE SET room=excluded.room,lot=excluded.lot,title=excluded.title,
        host=excluded.host,awards=excluded.awards,detail=excluded.detail,derived=excluded.derived,
        kind=excluded.kind,status=excluded.status,updated=excluded.updated,ends=excluded.ends,
        battery=excluded.battery,legacy=excluded.legacy
        WHERE room<>excluded.room OR lot<>excluded.lot OR title<>excluded.title OR host<>excluded.host
        OR awards<>excluded.awards OR detail<>excluded.detail OR derived<>excluded.derived
        OR kind<>excluded.kind OR status<>excluded.status OR updated<>excluded.updated
        OR ends<>excluded.ends OR battery IS NOT excluded.battery OR legacy<>excluded.legacy")?
        .execute(params![seq,p.room,p.lot,p.title,p.host,p.awards,p.detail,p.derived,p.kind,p.status,
            p.updated,p.ends,p.battery,p.legacy])?;
    if changed>0 {
        save_search_grams(db,seq,[p.room,p.lot,p.title,p.host,p.awards,p.detail,p.derived])?;
    }
    Ok(())
}
// 每行分别发布去重的一、二 Unicode scalar postings；精确残筛仍由 SQLite instr 保持旧大小写语义。
fn save_search_grams<'a>(db:&Connection,seq:i64,fields:impl IntoIterator<Item=&'a str>)->Result<()> {
    let mut grams=std::collections::BTreeSet::new();
    for field in fields {
        let chars=field.chars().collect::<Vec<_>>();
        for (index,&ch) in chars.iter().enumerate() {
            grams.insert(std::iter::once(ch).collect::<String>());
            if let Some(&next)=chars.get(index+1) { grams.insert([ch,next].into_iter().collect()); }
        }
    }
    db.execute("DELETE FROM lottery_search_grams WHERE seq=?",[seq])?;
    let mut insert=db.prepare_cached("INSERT INTO lottery_search_grams(gram,seq) VALUES(?,?)")?;
    for gram in grams { insert.execute(params![gram,seq])?; }
    Ok(())
}
/// 账号、房间和活动编号按十进制文本保存，覆盖 u64 全范围。
/// 迁移遇到重复身份就回滚，日常更新则沿用原序号，并为指定状态在同一事务中写入操作日志。
fn write_row(db:&Connection,row:&Record,import:bool)->Result<()> {
    const INSERT:&str="INSERT INTO lottery_records(uid,room,kind,lot,status,updated,ends,battery,legacy,payload) VALUES(?,?,?,?,?,?,?,?,?,?)";
    let sql=if import {format!("{INSERT} RETURNING seq")} else {format!("{INSERT} ON CONFLICT(uid,room,kind,lot) DO UPDATE SET status=excluded.status,updated=excluded.updated,ends=excluded.ends,battery=excluded.battery,legacy=excluded.legacy,payload=excluded.payload RETURNING seq")};
    let uid=row.uid.to_string();let room=row.room.to_string();let lot=row.id.to_string();
    let battery=personal_battery(row);
    let legacy=battery.is_some() && row.info.personal_amount.is_none();
    let updated=timestamp(row.updated);let ends=timestamp(row.end);
    let payload=serde_json::to_string(row)?;
    let seq:i64=db.prepare_cached(&sql)?.query_row(params![uid,room,row.kind,lot,row.status,updated,ends,battery,legacy,payload],|r|r.get(0))?;
    let fields=SearchProjection::new(row,&room,&lot,battery,legacy,updated,ends);
    save_projection(db,seq,&fields)?;
    if !import && SUBMITTED_STATUSES.contains(&row.status.as_str()) {
        db.execute("INSERT INTO operation_logs VALUES(?,?,?,?,?,?)",params![timestamp(now()),uid,room,row.kind,lot,row.status])?;
    }
    Ok(())
}
/// 统计单位为百分之一电池。已有结构化奖项时以其类型为准，避免把名称含“电池”的礼物重复折算。
fn personal_battery(row:&Record)->Option<u64>{
    if row.status!="win" || row.kind!="red" || row.info.prize_quality!=crate::lottery_info::PrizeQuality::Amount {return None;}
    if let Some(amount)=row.info.personal_amount {
        return match amount {
            crate::lottery_info::PersonalAmount::Battery(n) if n<=i64::MAX as u64 => Some(n),
            _ => None,
        };
    }
    // 旧版缺少奖项类型时只能按固定文案估算。反向格式化须与原文一致，汇总时另计这类记录的条数。
    let value=row.detail.strip_prefix("本人获得 ")?.strip_suffix(" 电池，请核对官方到账记录")?;
    let (whole,part)=value.split_once('.').unwrap_or((value,""));
    let fraction=match part.len(){0=>0,1=>part.parse::<u64>().ok()?.checked_mul(10)?,2=>part.parse().ok()?,_=>return None};
    whole.parse::<u64>().ok()?.checked_mul(100)?.checked_add(fraction).filter(|&v|crate::lottery_info::battery_value(v)==format!("{value} 电池") && v<=i64::MAX as u64)
}
// 一批记录的主表、检索投影和操作日志一起提交；任一行失败即由事务析构回滚。
pub fn save(db:&mut Connection,rows:&[Record])->Result<()> {
    let tx=db.transaction()?;
    for row in rows {write_row(&tx,row,false)?;}
    tx.commit()?; Ok(())
}
// 用账号、房间、类型、活动号的完整身份查全库，并复验 payload 身份，支撑内存之外的防重。
pub fn lookup(db:&Connection,uid:u64,room:u64,kind:&str,id:u64)->Result<Option<Record>> {
    let row=select_rows(db,"SELECT payload FROM lottery_records WHERE uid=? AND room=? AND kind=? AND lot=?",params![uid.to_string(),room.to_string(),kind,id.to_string()])?.pop();
    if let Some(r)=&row {ensure!((r.uid,r.room,r.kind.as_str(),r.id)==(uid,room,kind,id),"账本索引身份不一致");}
    Ok(row)
}
// 状态列表只来自账本常量。和 Record::ended 对齐，?1 是同一快照的当前秒。
fn ended_filter() -> String {
    let terminal=TERMINAL_STATUSES.join("','");
    let awaiting=AWAITING_STATUSES.join("','");
    let hints=HINT_STATUSES.join("','");
    format!("(status IN ('{terminal}') OR (ends>0 AND ends<=?1)
        OR (ends=0 AND (status IN ('{awaiting}') OR (status IN ('{hints}') AND updated<=?1-{HINT_RETENTION_SECONDS}))))")
}
/// 返回内存工作集和全库总数。最近一千条之外，仍需保留未来开奖、等待结果和未过期的无时刻记录。
/// 按序号取并集去重。更早的已结束记录仍可按完整身份查库，不能因内存未命中就当作首次发现。
pub fn working_set(db:&Connection,time:u64)->Result<(Vec<Record>,usize)>{
    let awaiting=AWAITING_STATUSES.join("','");
    let ended=ended_filter();
    let rows=select_rows(db,&format!("SELECT payload FROM lottery_records WHERE seq IN (
        SELECT seq FROM (SELECT seq FROM lottery_records ORDER BY updated DESC,seq LIMIT {RECENT_RECORDS})
        UNION SELECT seq FROM lottery_records WHERE ends>?1 OR status IN ('{awaiting}')
        OR (ends=0 AND NOT {ended})
    ) ORDER BY seq"),[timestamp(time)])?;
    let count:usize=db.query_row("SELECT count(*) FROM lottery_records",[],|r|r.get(0))?;
    Ok((rows,count))
}
/// 两个保留期分别生效，零表示停用相应清理。返回值只统计删除的抽奖记录。
/// 仅清理更新时间和已知开奖时间都早于边界的指定状态，保留中奖、待确认及开奖时间未知的记录。
pub fn maintenance(db:&mut Connection,history_days:u64,log_days:u64,time:u64)->Result<usize> {
    if history_days==0 && log_days==0 {return Ok(0);}
    // Older databases may already contain sync tables but not the key indexes.
    // Upgrade those indexes on the maintenance path itself, before acquiring
    // the delete transaction, so retention does not regress to repeated scans
    // when no sync import/edit has happened since the upgrade.
    if history_days>0 { sync::ensure_key_indexes(db)?; }
    let tx=db.transaction()?;
    let cutoff_for=|days:u64|timestamp(time.saturating_sub(days.saturating_mul(86400)));
    if log_days>0 {
        let cutoff=cutoff_for(log_days);
        tx.execute("DELETE FROM operation_logs WHERE at<?",[cutoff])?;
        tx.execute("DELETE FROM medal_tasks WHERE at<?",[cutoff])?;
    }
    let removed=if history_days>0 {
        let cutoff=cutoff_for(history_days);
        let prunable=PRUNABLE_STATUSES.join("','");
        let candidates:Vec<Record>={
            let mut stmt=tx.prepare(&format!("SELECT payload FROM lottery_records WHERE updated<?1 AND ends>0 AND ends<?1 AND status IN ('{prunable}')"))?;
            let payloads=stmt.query_map([cutoff],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            payloads.into_iter().map(|payload|serde_json::from_str(&payload).map_err(Into::into)).collect::<Result<_>>()?
        };
        // 表结构在当前事务中稳定；没有候选记录时仍跳过关联表检查。
        let has_table = |name: &str| -> Result<bool> {
            if candidates.is_empty() { return Ok(false); }
            #[cfg(test)]
            PRUNE_TABLE_QUERIES.set(PRUNE_TABLE_QUERIES.get() + 1);
            sync::table(&tx, name)
        };
        let claims = has_table("lottery_claims")?;
        let variants = has_table("sync_variants")?;
        let conflicts = has_table("sync_conflicts")?;
        for row in &candidates {
            let key=sync::Key::of(row);
            let (uid,room,lot)=(key.uid.to_string(),key.room.to_string(),key.lot.to_string());
            tx.execute("INSERT OR IGNORE INTO history_suppressions VALUES(?,?,?,?)",params![uid,room,key.kind,lot])?;
            if claims {
                tx.execute("DELETE FROM lottery_claims WHERE uid=? AND room=? AND kind=? AND lot=?",params![uid,room,key.kind,lot])?;
            }
            if variants || conflicts {
                let serialized=serde_json::to_string(&key)?;
                if variants {tx.execute("DELETE FROM sync_variants WHERE key=?",[&serialized])?;}
                if conflicts {tx.execute("DELETE FROM sync_conflicts WHERE key=?",[&serialized])?;}
            }
        }
        if sync::table(&tx,"sync_choices")? {
            sync::prune_orphan_choices(&tx)?;
        }
        tx.execute(&format!("DELETE FROM lottery_records WHERE updated<?1 AND ends>0 AND ends<?1 AND status IN ('{prunable}')"),[cutoff])?
    }else{0};
    tx.commit()?; Ok(removed)
}
pub fn medal(dir:&Path,uid:u64)->Result<Option<Vec<u8>>>{
    let db=open(dir)?;
    Ok(db.query_row("SELECT payload FROM medal_cache WHERE uid=?",[uid.to_string()],|row|row.get(0)).optional()?)
}
/// 缓存按账号覆盖。提供本轮统计时与缓存一并提交，避免只留下其中一项。
pub fn save_medal(dir:&Path,uid:u64,data:&[u8],batch:Option<(&str,String)>)->Result<()> {
    save_medal_observations(dir,uid,data,batch,&[])
}
/// 开关播记录与墙快照同一事务提交；迟到的偏好快照只可补充时间，不能回退已保存观测。
pub(crate) fn save_medal_observations(dir:&Path,uid:u64,data:&[u8],batch:Option<(&str,String)>,times:&[(u64,crate::model::StreamTimes)])->Result<()> {
    let mut db=open(dir)?;
    let tx=db.transaction()?;
    tx.execute("INSERT INTO medal_cache VALUES(?,?) ON CONFLICT(uid) DO UPDATE SET payload=excluded.payload",params![uid.to_string(),data])?;
    if let Some((action,stats))=batch {tx.execute("INSERT INTO medal_tasks VALUES(?,?,?,?)",params![now(),uid.to_string(),action,stats])?;}
    save_stream_times(&tx, times.iter().copied())?;
    tx.commit()?;Ok(())
}
fn save_stream_times(db: &Connection, times: impl Iterator<Item = (u64, crate::model::StreamTimes)>) -> Result<()> {
    let mut save=db.prepare_cached("INSERT INTO stream_times(anchor,last_live,last_offline) VALUES(?,?,?)
        ON CONFLICT(anchor) DO UPDATE SET
        last_live=nullif(max(coalesce(last_live,0),coalesce(excluded.last_live,0)),0),
        last_offline=nullif(max(coalesce(last_offline,0),coalesce(excluded.last_offline,0)),0)")?;
    for (anchor, times) in times {
        ensure!(anchor > 0, "开关播记录缺少主播身份");
        if times.last_live.is_some() || times.last_offline.is_some() {
            save.execute(params![anchor.to_string(), times.last_live.map(timestamp), times.last_offline.map(timestamp)])?;
        }
    }
    Ok(())
}

/// 只追加本次观察的变化。历史与最近时间同事务更新，绝不从偏好快照或旧时间倒推变化。
pub(crate) fn save_stream_events(db: &mut Connection, events: &[crate::model::StreamEvent]) -> Result<()> {
    if events.is_empty() { return Ok(()); }
    let tx = db.transaction()?;
    {
        let mut append = tx.prepare_cached("INSERT INTO stream_events(anchor,room,live,observed_at) VALUES(?,?,?,?)")?;
        for event in events {
            ensure!(event.room > 0 && event.anchor > 0 && event.observed_at > 0, "开关播观测缺少身份或时间");
            append.execute(params![event.anchor.to_string(), event.room.to_string(), event.live, event.observed_at])?;
        }
    }
    save_stream_times(&tx, events.iter().map(|event| (event.anchor, crate::model::StreamTimes {
        last_live: event.live.then_some(event.observed_at),
        last_offline: (!event.live).then_some(event.observed_at),
    })))?;
    tx.commit()?;
    Ok(())
}
pub(crate) fn stream_times(dir:&Path,anchors:&[u64])->Result<std::collections::HashMap<u64,crate::model::StreamTimes>> {
    let db=open(dir)?;
    let mut result=std::collections::HashMap::new();
    for batch in anchors.chunks(250) {
        let marks=vec!["?";batch.len()].join(",");
        let mut query=db.prepare_cached(&format!("SELECT anchor,last_live,last_offline FROM stream_times WHERE anchor IN ({marks})"))?;
        let mut rows=query.query(params_from_iter(batch.iter().map(u64::to_string)))?;
        while let Some(row)=rows.next()? {
            let anchor=row.get::<_,String>(0)?.parse::<u64>()?;
            let positive=|index|->rusqlite::Result<Option<u64>> {Ok(row.get::<_,Option<i64>>(index)?.and_then(|value|u64::try_from(value).ok()).filter(|&value|value>0))};
            result.insert(anchor,crate::model::StreamTimes{last_live:positive(1)?,last_offline:positive(2)?});
        }
    }
    Ok(result)
}

/// 详情读旧版最近观测时不建库、不迁移；这些值只用于摘要，不追加到历史事件。
pub(crate) fn stream_times_for_anchor(dir: &Path, anchor: u64) -> Result<Option<crate::model::StreamTimes>> {
    if anchor == 0 { return Ok(None); }
    let db = read_only(dir)?;
    if !sync::table(&db, "stream_times")? { return Ok(None); }
    Ok(db.query_row("SELECT last_live,last_offline FROM stream_times WHERE anchor=?", [anchor.to_string()], |row| {
        let positive = |index| -> rusqlite::Result<Option<u64>> {
            Ok(row.get::<_, Option<i64>>(index)?.and_then(|time| u64::try_from(time).ok()).filter(|&time| time > 0))
        };
        Ok(crate::model::StreamTimes { last_live: positive(0)?, last_offline: positive(1)? })
    }).optional()?)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StreamHistory {
    pub rows: Vec<crate::model::StreamEvent>,
    pub total: usize,
    pub page: usize,
}

/// 只查本机记录，按规范房间号和已知主播身份隔离。计数和当前页来自同一快照。
pub(crate) fn stream_history(dir: &Path, room: u64, anchor: Option<u64>, page: usize, limit: usize) -> Result<StreamHistory> {
    ensure!(room > 0 && anchor != Some(0), "开关播历史查询缺少有效房间或主播身份");
    let mut db = read_only(dir)?;
    let tx = db.transaction()?;
    if !sync::table(&tx, "stream_events")? { return Ok(StreamHistory::default()); }
    let mut args = vec![Value::Text(room.to_string())];
    let filter = if let Some(anchor) = anchor {
        args.push(Value::Text(anchor.to_string()));
        "room=? AND anchor=?"
    } else { "room=?" };
    let total: usize = tx.query_row(&format!("SELECT count(*) FROM stream_events WHERE {filter}"),
        params_from_iter(&args), |row| row.get(0))?;
    let limit = limit.clamp(1, 200);
    let page = page.min(total.saturating_sub(1) / limit);
    args.extend([Value::Integer(limit as i64), Value::Integer((page * limit) as i64)]);
    let mut query = tx.prepare(&format!("SELECT seq,anchor,live,observed_at FROM stream_events WHERE {filter}
        ORDER BY observed_at DESC,seq DESC LIMIT ? OFFSET ?"))?;
    let mut records = query.query(params_from_iter(&args))?;
    let mut rows = Vec::with_capacity(limit);
    while let Some(row) = records.next()? {
        rows.push(crate::model::StreamEvent {
            seq: row.get(0)?, anchor: row.get_ref(1)?.as_str()?.parse()?, room,
            live: row.get(2)?, observed_at: row.get(3)?,
        });
    }
    Ok(StreamHistory { rows, total, page })
}

/// 只恢复配置中的主播名与对应的规范号。直播状态、标题和连接状态等待本轮确认。
pub fn saved_hosts(db:&Connection,sources:&[u64])->Result<Vec<crate::model::RoomSnapshot>> {
    const BATCH: usize = 250;
    let mut rooms = Vec::new();
    for batch in sources.chunks(BATCH) {
        let placeholders = vec!["?"; batch.len()].join(",");
        let mut query = db.prepare_cached(&format!("SELECT source,room,name FROM rooms WHERE source IN ({placeholders})"))?;
        #[cfg(test)] HOST_QUERIES.set(HOST_QUERIES.get()+1);
        let mut rows = query.query(params_from_iter(batch.iter().map(u64::to_string)))?;
        let mut hosts = std::collections::HashMap::with_capacity(batch.len());
        while let Some(row) = rows.next()? {
            let source = row.get_ref(0)?.as_str()?.parse::<u64>()?;
            let id = row.get_ref(1)?.as_str()?.parse::<u64>();
            let name: String = row.get(2)?;
            let Ok(id) = id else { continue };
            if id > 0 && !name.trim().is_empty() {
                hosts.insert(source, crate::model::RoomSnapshot {source,id,name,..Default::default()});
            }
        }
        // IN 不承诺返回顺序，同批重复的配置号也要逐一恢复。
        rooms.extend(batch.iter().filter_map(|source| hosts.get(source).cloned()));
    }
    Ok(rooms)
}
/// 按配置号保存已取得直播状态的房间。暂时查不到状态时保留上次的资料，内容未变时跳过更新。
pub fn save_rooms(db:&mut Connection,rooms:&[crate::model::RoomSnapshot])->Result<()> {
    let tx=db.transaction()?;
    {
        let mut save=tx.prepare_cached("INSERT INTO rooms VALUES(?,?,?,?) ON CONFLICT(source) DO UPDATE SET room=excluded.room,name=excluded.name,title=excluded.title WHERE room<>excluded.room OR name<>excluded.name OR title<>excluded.title")?;
        for room in rooms.iter().filter(|r|r.live.is_some()) {
            save.execute(params![room.source.to_string(),room.id.to_string(),room.name,room.title])?;
        }
    }
    tx.commit()?;Ok(())
}
// 手动备份使用纳秒时间戳命名，不参与每日副本的七份轮转。
pub fn backup(dir:&Path)->Result<PathBuf>{
    let db=read_only(dir)?;
    let folder=dir.join("backups"); fs::create_dir_all(&folder)?;
    let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let output=folder.join(format!("data-{stamp}.db"));
    backup_to(&db,&output)?;
    Ok(output)
}
// 在线备份可包含已提交但尚在 WAL 中的变更。核验副本后切换到回滚日志模式，再发布独立的数据库文件。
fn backup_to(db:&Connection,output:&Path)->Result<()> {
    let temp=output.with_extension("partial");
    fs::File::create_new(&temp)?;
    // 独占创建成功后才负责清理。退出闭包先释放 SQLite 连接，清理失败不覆盖原始错误。
    let result=(|| -> Result<()> {
        db.backup(rusqlite::MAIN_DB,&temp,None)?;
        let check=Connection::open(&temp)?;
        verify(&check)?;
        let result:String=check.query_row("PRAGMA quick_check",[],|r|r.get(0))?;
        ensure!(result=="ok","备份完整性校验失败");
        check.execute_batch("PRAGMA journal_mode=DELETE;")?;
        drop(check);
        backups::rename_new(&temp,output)?;
        Ok(())
    })();
    if result.is_err() {let _=fs::remove_file(&temp);}
    result
}

// 历史分页与 CSV 导出的共同筛选；页码从零开始，wins 优先于普通状态筛选。
#[derive(Default,Clone,Debug,PartialEq,Eq)]
pub struct Query {
    pub ended: bool,
    pub wins: bool,
    /// 精确房间身份；与自由文本关键词独立，覆盖所有账号。
    pub room: Option<std::num::NonZeroU64>,
    pub status: Option<&'static str>,
    pub kind: Option<&'static str>,
    /// 按本地日历计算，包含今天。0 表示不限更新时间。
    pub days: u8,
    pub search: String,
    pub page: usize,
    pub limit: usize,
}
impl Query {
    fn effective_status(&self) -> Option<&'static str> {
        if self.wins {
            Some("win")
        } else {
            self.status
        }
    }

    pub fn filtered(&self) -> bool {
        self.room.is_some() || self.wins || self.status.is_some() || self.kind.is_some() || self.days != 0 || !self.search.is_empty()
    }
}
// 同一读事务取得的当前页与全筛选集汇总；battery 为百分之一电池，queried_at 为 Unix 秒。
#[derive(Default)]
pub struct History {
    pub rows:Vec<Record>,
    pub total:usize,
    pub wins:usize,
    pub losses:usize,
    pub joined:usize,
    pub uncertain:usize,
    pub unknown:usize,
    pub queried_at:u64,
    pub next_day:Option<u64>,
    pub battery:u64,
    pub legacy_battery_count:usize,
    pub page:usize,
}
// 投影字段在写入时由同一份 Record 生成，包含与卡片相同的派生红标题。
// instr 保留原来区分大小写的子串语义；房间号和抽奖编号仍是精确相等，不因包含检索而改变。
const SEARCH_TEXT: &str = "(p.room=?2 OR p.lot=?2 OR instr(p.title,?2)>0
    OR instr(p.host,?2)>0 OR instr(p.awards,?2)>0 OR instr(p.detail,?2)>0 OR instr(p.derived,?2)>0)";
const FTS_MATCHES: &str = " AND p.seq IN (SELECT rowid FROM lottery_search_fts WHERE lottery_search_fts MATCH ?3)";
const GRAM_MATCHES: &str = " AND p.seq IN (SELECT seq FROM lottery_search_grams WHERE gram=?3)";
const DRAW_TIME: &str = "coalesce(nullif(p.ends,0),p.updated)";
const HISTORY_ORDER: &str = " ORDER BY draw_time DESC,p.updated DESC,p.seq";

enum SearchCandidate {
    Fts(String),
    Gram(String),
}
// trigram 至少需要三个 Unicode 标量；一/二标量改查精确 gram posting，NUL 沿旧残筛路径处理。
// FTS 使用短语字面量，双引号翻倍，避免把 * - OR 等当成查询语法。
fn search_candidate(search: &str) -> Option<SearchCandidate> {
    if search.contains('\0') { return None; }
    let chars=search.chars().collect::<Vec<_>>();
    match chars.len() {
        0=>None,
        1|2=>Some(SearchCandidate::Gram(chars.iter().copied().collect())),
        _=>Some(SearchCandidate::Fts(format!("\"{}\"",search.replace('"',"\"\"")))),
    }
}

// 计算两个本地零点再转为 Unix 秒，夏令时切换日不一定有 86400 秒。
fn local_days(time: i64, days: u8, zone: &jiff::tz::TimeZone) -> Result<(i64, i64)> {
    let today = zone.to_datetime(jiff::Timestamp::from_second(time)?).date();
    let first = today.checked_sub(jiff::Span::new().days(i64::from(days) - 1))?;
    let start = zone.to_timestamp(first.at(0, 0, 0, 0))?.as_second();
    let end = zone.to_timestamp(today.tomorrow()?.at(0, 0, 0, 0))?.as_second();
    Ok((start, end))
}

// 汇总、分页和导出共用投影条件。?1 为当前秒、?2 为关键词；可选 FTS 查询固定为 ?3，
// 其他参数用实际下标显式绑定，避免可选筛选改变匿名参数编号。
struct HistoryFilter {
    sql: String,
    args: Vec<Value>,
    range: Option<(i64, i64)>,
    fts: bool,
    gram: bool,
}
impl HistoryFilter {
    fn new(query: &Query, time: i64) -> Result<Self> {
        let mut sql = String::from(" WHERE ?1>=0 AND ?2 IS NOT NULL");
        let mut args = vec![time.into(), query.search.clone().into()];
        let candidate=(!query.search.is_empty()).then(||search_candidate(&query.search)).flatten();
        let fts=matches!(candidate,Some(SearchCandidate::Fts(_)));
        let gram=matches!(candidate,Some(SearchCandidate::Gram(_)));
        if let Some(candidate)=&candidate {
            let value=match candidate {SearchCandidate::Fts(value)|SearchCandidate::Gram(value)=>value};
            args.push(Value::Text(value.clone()));
        }
        if let Some(room) = query.room {
            let index=args.len()+1;
            sql.push_str(&format!(" AND p.room=?{index}"));
            args.push(room.to_string().into());
        }
        if query.ended && !query.wins {
            sql.push_str(" AND ");
            let ended=ended_filter();
            sql.push_str(&ended.replace("status", "p.status").replace("ends", "p.ends").replace("updated", "p.updated"));
        }
        if let Some(status) = query.effective_status() {
            let index=args.len()+1;
            sql.push_str(&format!(" AND p.status=?{index}"));
            args.push(status.to_owned().into());
        }
        if let Some(kind) = query.kind {
            let index=args.len()+1;
            sql.push_str(&format!(" AND p.kind=?{index}"));
            args.push(kind.to_owned().into());
        }
        let range = if query.days != 0 {
            let zone = jiff::tz::TimeZone::try_system().context("无法读取系统时区")?;
            let (start, end) = local_days(time, query.days, &zone)?;
            let start_index=args.len()+1;
            let end_index=start_index+1;
            sql.push_str(&format!(" AND p.updated>=?{start_index} AND p.updated<?{end_index}"));
            args.extend([Value::Integer(start), Value::Integer(end)]);
            Some((start, end))
        } else { None };
        if !query.search.is_empty() {
            sql.push_str(" AND ");
            sql.push_str(SEARCH_TEXT);
        }
        Ok(Self {
            sql,
            args,
            range,
            fts,
            gram,
        })
    }
}

// 开奖时间（未知时用更新时间）、更新时间、首次写入序号。以 SQLite 实际键为准。
#[derive(Clone, Copy)]
struct PageCursor {
    page: usize,
    limit: usize,
    first: (i64, i64, i64),
    last: (i64, i64, i64),
}

// 游标随同一快照的汇总一起失效，不缓存行。data_version 只在同一只读连接中有比较意义。
struct Summary {
    query: Query,
    cursor: Option<PageCursor>,
    range: Option<(i64, i64)>,
    version: i64,
    at: i64,
    until: Option<i64>,
    total: usize,
    wins: usize,
    losses: usize,
    joined: usize,
    uncertain: usize,
    unknown: usize,
    battery: u64,
    legacy: usize,
}
impl Summary {
    // 页号不影响汇总复用；连接版本、筛选、本地日期范围或已结束判定边界变化则失效。
    fn valid(&self,q:&Query,version:i64,t:i64,range:Option<(i64,i64)>)->bool {
        self.version==version && self.query.search==q.search && self.query.ended==q.ended && self.query.wins==q.wins
            && self.query.room==q.room && self.query.status==q.status && self.query.kind==q.kind && self.range==range
            && (!(q.ended && !q.wins) || (t>=self.at && self.until.is_none_or(|until|t<until)))
    }
}
// 持续持有同一只读连接以比较 data_version，并缓存汇总和相邻页定位键，不缓存完整历史行。
#[derive(Default)]
pub struct HistoryReader {
    source: Option<(PathBuf,Connection)>,
    summary: Option<Summary>,
    #[cfg(test)] aggregations: usize,
    #[cfg(test)] offset_rows: usize,
    #[cfg(test)] forward_only: bool,
}
#[cfg(test)]
// 仅测试使用的一次性入口；实际界面复用 HistoryReader，保留连接与翻页缓存。
pub fn history(dir:&Path,query:&Query,time:u64)->Result<History> {
    HistoryReader::default().page(dir,query,time)
}
impl HistoryReader {
pub(crate) fn release_idle(&mut self) -> bool {
    if self.source.is_none() { return false; }
    *self = Self::default();
    true
}
// 目录切换时重建连接；单页汇总与记录来自同一事务，允许缓存失效后重新聚合。
pub fn page(&mut self,dir:&Path,query:&Query,time:u64)->Result<History> {
    if self.source.as_ref().is_none_or(|(path,_)|path!=dir) {
        self.source=Some((dir.to_owned(),read_only(dir)?));
        self.summary=None;
    }
    let (_,db)=self.source.as_mut().unwrap();
    let tx=db.transaction()?;
    let version=data_version(&tx)?;
    let time=timestamp(time);
    let HistoryFilter{sql:filter,mut args,range,fts,gram}=HistoryFilter::new(query,time)?;
    if !self.summary.as_ref().is_some_and(|s|s.valid(query,version,time,range)) {
    #[cfg(test)] {self.aggregations+=1;}
    // 已结束列表会随时钟变化。取所有活动中下一个可能改变归档状态的时刻，覆盖跨页的记录。
    let until=if query.ended && !query.wins {
        let hints=HINT_STATUSES.join("','");
        tx.query_row(&format!("SELECT min(boundary) FROM (
            SELECT min(ends) AS boundary FROM lottery_records WHERE ends>?1
            UNION ALL SELECT min(updated)+{HINT_RETENTION_SECONDS} FROM lottery_records
                WHERE ends=0 AND status IN ('{hints}') AND updated>?1-{HINT_RETENTION_SECONDS})"),
            [time],|r|r.get(0))?
    } else {None};
    // 汇总只读覆盖投影，不读取 payload。无筛选时仍用各状态的覆盖索引计数；
    // 有 FTS/短词 posting 候选时先物化命中序号，再按主键读取投影，避免逐行 JSON 解码。
    let (counts,summary_only)=if !query.ended && !query.filtered() {
        ("(SELECT count(*) FROM lottery_search),count(*),
          (SELECT count(*) FROM lottery_search WHERE status='lose'),
          (SELECT count(*) FROM lottery_search WHERE status='joined'),
          (SELECT count(*) FROM lottery_search WHERE status='uncertain'),
          (SELECT count(*) FROM lottery_search WHERE status='result_unknown')", " AND p.status='win'")
    } else {
        ("count(*),count(*) FILTER(WHERE p.status='win'),count(*) FILTER(WHERE p.status='lose'),
          count(*) FILTER(WHERE p.status='joined'),count(*) FILTER(WHERE p.status='uncertain'),
          count(*) FILTER(WHERE p.status='result_unknown')","")
    };
    let source=if fts || gram {
        let candidates=if fts {"SELECT rowid FROM lottery_search_fts WHERE lottery_search_fts MATCH ?3"}
            else {"SELECT seq FROM lottery_search_grams WHERE gram=?3"};
        format!("WITH matches(seq) AS MATERIALIZED ({candidates})
            SELECT {counts},coalesce(sum(p.battery),0),
            count(*) FILTER(WHERE p.battery IS NOT NULL AND p.legacy=1)
            FROM matches m JOIN lottery_search p ON p.seq=m.seq{filter}{summary_only}"
                )
            } else {
                format!(
                    "SELECT {counts},coalesce(sum(p.battery),0),
            count(*) FILTER(WHERE p.battery IS NOT NULL AND p.legacy=1)
            FROM lottery_search p{filter}{summary_only}"
                )
            };
            self.summary = Some(tx.query_row(&source, params_from_iter(&args), |r| {
                Ok(Summary {
                    query: query.clone(),
                    cursor: None,
                    range,
                    version,
                    at: time,
                    until,
                    total: r.get(0)?,
                    wins: r.get(1)?,
                    losses: r.get(2)?,
                    joined: r.get(3)?,
                    uncertain: r.get(4)?,
                    unknown: r.get(5)?,
                    battery: r.get(6)?,
                    legacy: r.get(7)?,
                })
            })?);
        }
        let s = self.summary.as_mut().unwrap();
        let mut result = History {
            total: s.total,
            wins: s.wins,
            losses: s.losses,
            joined: s.joined,
            uncertain: s.uncertain,
            unknown: s.unknown,
            queried_at: time as u64,
            next_day: range.map(|(_, end)| end as u64),
            battery: s.battery,
            legacy_battery_count: s.legacy,
            ..History::default()
        };
        if result.total == 0 {
            return Ok(result);
        }
        // 读取器允许调用方只取一条，配置页的最小页长只约束用户设置。
        let limit = query
            .limit
            .clamp(1, crate::model::MAX_HISTORY_PAGE_SIZE as usize);
        result.page = query.page.min((result.total - 1) / limit);
        // 相邻页优先使用游标；没有可用游标时从较近的一端读取。
        let seek = s
            .cursor
            .filter(|c| c.limit == limit && c.page.abs_diff(result.page) == 1);
        let mut backwards = seek.is_some_and(|c| c.page > result.page);
        let membership = if fts {
            FTS_MATCHES
        } else if gram {
            GRAM_MATCHES
        } else {
            ""
        };
        let filtered_format = format!("SELECT r.payload,{DRAW_TIME} AS draw_time,p.updated,p.seq
        FROM lottery_search p CROSS JOIN lottery_records r ON r.seq=p.seq{filter}{membership}");
        let sql = if let Some(cursor) = seek {
            // 三个互斥索引区间各取至多一页，等值前缀不参与段内排序，避免扫描全部同秒记录。
            let ((draw, updated, seq), seq_op, time_op, order) = if backwards {
                (cursor.first, "<", ">", " ORDER BY draw_time,p.updated,p.seq DESC")
            } else {
                (cursor.last, ">", "<", HISTORY_ORDER)
            };
            let first = args.len() + 1;
            let second = first + 1;
            let third = second + 1;
            let fourth = third + 1;
            args.extend([draw, updated, seq, limit as i64].map(Value::Integer));
            let ties = if backwards { "p.updated,p.seq DESC" } else { "p.updated DESC,p.seq" };
            let merge = if backwards { "draw_time,updated,seq DESC" } else { "draw_time DESC,updated DESC,seq" };
            format!(
                "SELECT * FROM ({filtered_format} AND {DRAW_TIME}=?{first} AND p.updated=?{second} AND p.seq{seq_op}?{third} ORDER BY {ties} LIMIT ?{fourth})
                 UNION ALL SELECT * FROM ({filtered_format} AND {DRAW_TIME}=?{first} AND p.updated{time_op}?{second} ORDER BY {ties} LIMIT ?{fourth})
                 UNION ALL SELECT * FROM ({filtered_format} AND {DRAW_TIME}{time_op}?{first}{order} LIMIT ?{fourth})
                 ORDER BY {merge} LIMIT ?{fourth}"
            )
        } else {
            let start = result.page * limit;
            // 反向扫描时只取末页实际长度，否则会带入上一页的记录。
            let len = limit.min(result.total - start);
            let tail = result.total - start - len;
            backwards = tail < start;
            #[cfg(test)]
            {
                backwards &= !self.forward_only;
            }
            let (offset, order) = if backwards {
                (tail, " ORDER BY draw_time ASC,p.updated ASC,p.seq DESC")
            } else {
                (start, HISTORY_ORDER)
            };
            #[cfg(test)]
            {
                self.offset_rows += offset;
            }
            let first = args.len() + 1;
            let second = first + 1;
            args.extend([Value::Integer(len as i64), Value::Integer(offset as i64)]);
            format!("{filtered_format}{order} LIMIT ?{first} OFFSET ?{second}")
        };
        let mut next = None;
        result.rows = select_records(&tx, &sql, params_from_iter(&args), |row| {
            let key = (row.get(1)?, row.get(2)?, row.get(3)?);
            let cursor = next.get_or_insert(PageCursor {
                page: result.page,
                limit,
                first: key,
                last: key,
            });
            if backwards {
                cursor.first = key;
            } else {
                cursor.last = key;
            }
            Ok(())
        })?;
        if backwards {
            result.rows.reverse();
        }
        s.cursor = next;
        Ok(result)
    }
}

/// 使用一条只读查询固定导出快照，逐行处理全部匹配项。仅在完整写入后发布 CSV。
pub fn export_history(dir: &Path, query: &Query, time: u64) -> Result<(PathBuf, usize)> {
    let db = read_only(dir)?;
    let folder = dir.join("exports");
    fs::create_dir_all(&folder)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let path = folder.join(format!("records-{stamp}.csv"));
    let count = export_history_to(&db, query, time, &path)?;
    Ok((path, count))
}

fn export_history_to(db: &Connection, query: &Query, time: u64, path: &Path) -> Result<usize> {
    let partial = path.with_extension("partial");
    let file = fs::File::create_new(&partial)?;
    let result = stream_history_csv(db, query, time, BufWriter::new(file)).and_then(|count| {
        backups::rename_new(&partial, path).context("发布导出文件失败，请检查目标是否已存在或被占用")?;
        Ok(count)
    });
    if result.is_err() { let _ = fs::remove_file(&partial); }
    result
}

// 忽略分页参数导出全部匹配行，以固定排序逐行写入带 BOM 的 CSV，文本转义复用日志导出规则。
fn stream_history_csv(
    db: &Connection,
    query: &Query,
    time: u64,
    mut out: impl Write,
) -> Result<usize> {
    use crate::csv_export::csv_cell;
    let HistoryFilter {
        sql,
        args,
        fts,
        gram,
        ..
    } = HistoryFilter::new(query, timestamp(time))?;
    let membership = if fts {
        FTS_MATCHES
    } else if gram {
        GRAM_MATCHES
    } else {
        ""
    };
    let mut stmt = db.prepare(&format!("SELECT r.payload,p.battery,{DRAW_TIME} AS draw_time
        FROM lottery_search p CROSS JOIN lottery_records r ON r.seq=p.seq{sql}{membership}{HISTORY_ORDER}"))?;
    let mut rows = stmt.query(params_from_iter(&args))?;
    let zone = jiff::tz::TimeZone::try_system().context("无法读取系统时区")?;
    let local = |seconds: u64| {
        if seconds == 0 {
            return String::new();
        }
        jiff::Timestamp::from_second(timestamp(seconds))
            .map(|t| {
                zone.to_datetime(t)
                    .strftime("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|_| seconds.to_string())
    };
    out.write_all("\u{feff}更新时间,开奖时间,直播间,抽奖编号,主播,类型,奖品,状态,说明,本人所得电池,旧文案估算\r\n".as_bytes())?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let item: Record =
            serde_json::from_str(row.get_ref(0)?.as_str()?).context("参与记录无法解析")?;
        let display = crate::lottery_display::record_row(&item, time);
        let amount: Option<u64> = row.get(1)?;
        let legacy = amount.is_some() && item.info.personal_amount.is_none();
        let battery = amount
            .map(|n| format!("{}.{:02}", n / 100, n % 100))
            .unwrap_or_default();
        write!(
            out,
            "{},{},{},{},{},{},{},{},{},{},{}\r\n",
            local(item.updated),
            local(item.end),
            item.room,
            item.id,
            csv_cell(&item.info.host),
            csv_cell(&display.kind_label),
            csv_cell(item.display_title()),
            csv_cell(display.status_label),
            csv_cell(&item.detail),
            battery,
            if legacy { "是" } else { "" }
        )?;
        count += 1;
    }
    out.flush()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    // 数据库回归使用独立临时目录或内存库；显式忽略的基准测试才按指定行数生成大库。
    use super::*;
    use crate::ledger::Ledger;
    use crate::model::{RoomSnapshot, View};
    use std::sync::{Arc, Mutex};

    pub(super) struct Sandbox(pub(super) PathBuf);
    impl Sandbox {
        pub(super) fn new() -> Self {
            static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "bili-sqlite-测试-{}-{}-{id}",
                std::process::id(),
                now()
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn row(id:u64,status:&str)->Record {
        Record{uid:u64::MAX,room:7,id,kind:"red".into(),title:"红包".into(),status:status.into(),updated:id,end:1,detail:String::new(),info:Default::default()}
    }
    // 迁移前真实 v1 主表的精简副本；不含后来增加的投影列、附表、触发器和索引。
    const LEGACY_V1: &str = "
        CREATE TABLE lottery_records(
          seq INTEGER PRIMARY KEY, uid TEXT NOT NULL, room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL,
          status TEXT NOT NULL, updated INTEGER NOT NULL, ends INTEGER NOT NULL, battery INTEGER,
          payload TEXT NOT NULL CHECK(json_valid(payload)), UNIQUE(uid,room,kind,lot));
        CREATE INDEX recent ON lottery_records(updated DESC, seq);
        CREATE INDEX by_status ON lottery_records(status,updated DESC,seq);
        CREATE INDEX by_end ON lottery_records(ends);
        CREATE TABLE operation_logs(at INTEGER NOT NULL, uid TEXT NOT NULL, room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL, status TEXT NOT NULL);
        CREATE INDEX log_age ON operation_logs(at);
        PRAGMA application_id=1112298066; PRAGMA user_version=1;";
    fn old_database(dir:&Path,rows:&[Record])->Result<()> {
        let db=Connection::open(dir.join("data.db"))?;
        db.execute_batch(LEGACY_V1)?;
        let tx=db.unchecked_transaction()?;
        let mut insert=tx.prepare("INSERT INTO lottery_records(uid,room,kind,lot,status,updated,ends,battery,payload) VALUES(?,?,?,?,?,?,?,?,?)")?;
        for row in rows {
            insert.execute(params![row.uid.to_string(),row.room.to_string(),&row.kind,row.id.to_string(),
                &row.status,timestamp(row.updated),timestamp(row.end),personal_battery(row),serde_json::to_string(row)?])?;
        }
        drop(insert);
        tx.commit()?;
        Ok(())
    }
    const RETIRED_SEARCH_COLUMNS: [&str;5] = ["search_title","search_host","search_awards","search_detail","search_red_title"];
    fn with_retired_search_columns(db:&Connection)->Result<()> {
        db.execute_batch("ALTER TABLE lottery_records ADD COLUMN legacy INTEGER NOT NULL DEFAULT 0;
            UPDATE lottery_records SET legacy=99;")?;
        for column in RETIRED_SEARCH_COLUMNS {
            db.execute_batch(&format!("ALTER TABLE lottery_records ADD COLUMN {column} TEXT NOT NULL DEFAULT ''"))?;
            db.execute(&format!("UPDATE lottery_records SET {column}=?"),["旧检索列原值"])?;
        }
        Ok(())
    }
    fn check_retired_search_columns(db:&Connection,present:bool)->Result<()> {
        let mut stmt=db.prepare("PRAGMA table_info(lottery_records)")?;
        let columns=stmt.query_map([],|row|row.get::<_,String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for column in RETIRED_SEARCH_COLUMNS {
            assert_eq!(columns.iter().any(|name|name==column),present,"column {column}");
            if present {
                let value:String=db.query_row(&format!("SELECT {column} FROM lottery_records WHERE lot='1'"),[],|row|row.get(0))?;
                assert_eq!(value,"旧检索列原值","retained value for {column}");
            }
        }
        Ok(())
    }
    fn history_search_schema(db:&Connection)->Result<Vec<(String,String,String)>> {
        let mut stmt=db.prepare("SELECT type,name,sql FROM sqlite_schema
            WHERE name GLOB 'lottery_search*' OR name GLOB 'search_*' OR name='lottery_records_search_cleanup'
            ORDER BY type,name")?;
        let rows=stmt.query_map([],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    // 原实现的可读参照，仅用于新检索投影的关键词和汇总一致性测试。
    fn reference_matches(row:&Record,search:&str)->bool {
        row.room.to_string()==search || row.id.to_string()==search || row.title.contains(search)
            || row.info.host.contains(search) || row.info.awards.contains(search) || row.detail.contains(search)
            || (row.kind=="red" && row.info.derived_red_title(&row.title).is_some_and(|title|title.contains(search)))
    }
    fn check_history_parity(
        dir: &Path,
        rows: &[Record],
        time: u64,
        searches: &[&str],
    ) -> Result<()> {
        let mut reader = HistoryReader::default();
        for search in searches {
            let q = Query {
                search: (*search).into(),
                limit: 1000,
                ..Default::default()
            };
            let got = reader.page(dir, &q, time)?;
            let mut expected = rows
                .iter()
                .filter(|row| reference_matches(row, search))
                .collect::<Vec<_>>();
            expected.sort_by_key(|row| std::cmp::Reverse((
                timestamp(if row.end == 0 { row.updated } else { row.end }), timestamp(row.updated)
            )));
            assert_eq!(got.total, expected.len(), "total for {search:?}");
            assert_eq!(
                got.wins,
                expected.iter().filter(|row| row.status == "win").count(),
                "wins for {search:?}"
            );
            assert_eq!(
                got.battery,
                expected
                    .iter()
                    .filter_map(|row| personal_battery(row))
                    .sum::<u64>(),
                "battery for {search:?}"
            );
            assert_eq!(
                got.legacy_battery_count,
                expected
                    .iter()
                    .filter(
                        |row| personal_battery(row).is_some() && row.info.personal_amount.is_none()
                    )
                    .count(),
                "legacy for {search:?}"
            );
            assert_eq!(
                got.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
                expected.iter().map(|row| row.id).collect::<Vec<_>>(),
                "rows for {search:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn history_search_migration_is_atomic_idempotent_and_keeps_queries_in_sync()->Result<()> {
        let mut rows=(1..=8).map(|id|Record{updated:id*10,..row(id,"lose")}).collect::<Vec<_>>();
        rows[0].status="win".into();rows[0].info.prize_quality=crate::lottery_info::PrizeQuality::Amount;
        rows[0].info.personal_amount=Some(crate::lottery_info::PersonalAmount::Battery(225));
        rows[1].status="win".into();rows[1].info.prize_quality=crate::lottery_info::PrizeQuality::Amount;
        rows[1].detail="本人获得 6.05 电池，请核对官方到账记录".into();
        rows[2].info=LotteryInfo::capture("red","主播甲",&serde_json::json!({"rp_type":3,"sender_name":"测试发包人"}));
        rows[3].info=LotteryInfo::capture("red","主播乙",&serde_json::json!({"rp_type":4,"awards":[{"gift_name":"亲密度"}]}));
        rows[4].info=LotteryInfo::capture("red","主播丙",&serde_json::json!({"awards":[{"gift_name":"0.1折上舰","num":5}]}));
        rows[2].title="人气红包".into();rows[3].title="人气红包".into();rows[4].title="人气红包".into();
        rows[5].room=70;
        rows[5].title="abc 100%_ 礼物\"quoted\"\0𐐀😀火".into();rows[5].detail="Case-sensitive DETAIL".into();
        rows[6].kind="anchor".into();rows[6].title="天选 限定礼物".into();rows[6].info.host="测试主播名称 42".into();
        rows[7].title="红包".into();rows[7].info.battery=true;rows[7].status="found".into();rows[7].end=0;
        let mut expected_schema=None;
        // 首次 JSON 导入、原始 v1、已带闲置列的 v1，必须得到相同的检索对象和运行结果。
        for (old,retired_columns) in [(false,false),(true,false),(true,true)] {
            let dir=Sandbox::new();
            let mut rows=rows.clone();
            if old {
                old_database(&dir.0,&rows)?;
                if retired_columns {with_retired_search_columns(&Connection::open(dir.0.join("data.db"))?)?;}
            } else {
                fs::write(dir.0.join("records.json"),serde_json::to_vec(&rows)?)?;
            }
            let db=open(&dir.0)?;
            let schema=history_search_schema(&db)?;
            if let Some(expected)=&expected_schema {assert_eq!(&schema,expected);} else {expected_schema=Some(schema);}
            verify(&db)?;
            check_retired_search_columns(&db,retired_columns)?;
            assert_eq!(select_rows(&db,"SELECT payload FROM lottery_records ORDER BY seq",[])?,rows);
            let count:i64=db.query_row("SELECT count(*) FROM lottery_search",[],|r|r.get(0))?;
            assert_eq!(count,rows.len() as i64);
            for table in ["lottery_records","lottery_search"] {
                let legacy:Vec<i64>={
                    let mut stmt=db.prepare(&format!("SELECT legacy FROM {table} ORDER BY seq"))?;
                    let rows=stmt.query_map([],|r|r.get(0))?;
                    rows.collect::<rusqlite::Result<_>>()?
                };
                assert_eq!(legacy,[0,1,0,0,0,0,0,0]);
            }
            let searches=["红包","电池红包","亲密度红包","舰长红包","人气红包","池红","abc","ABC","quoted","t\"q","100%_","限定礼物","测试主播名称 42","7","70","6","人","𐐀","😀火","\0𐐀","不存在稀有词","%_"];
            check_history_parity(&dir.0,&rows,1000,searches.as_slice())?;
            assert_eq!(history(&dir.0,&Query{search:"70".into(),..Default::default()},1000)?.rows.iter().map(|row|row.id).collect::<Vec<_>>(),[6]);
            assert!(!history(&dir.0,&Query{search:"7".into(),..Default::default()},1000)?.rows.iter().any(|row|row.id==6),"room 70 must not substring-match room 7");
            db.execute_batch("INSERT INTO lottery_search_fts(lottery_search_fts) VALUES('integrity-check')")?;
            drop(db);
            // 新连接上的总写入量为零，直接排除二次打开时的回填和 FTS rebuild。
            let mut db=open(&dir.0)?;
            assert_eq!(db.total_changes(),0,"second open must not backfill or rebuild FTS");
            assert_eq!(db.query_row("SELECT count(*) FROM lottery_search",[],|r|r.get::<_,i64>(0))?,rows.len() as i64);
            assert_eq!(db.query_row("SELECT count(*) FROM lottery_search_meta",[],|r|r.get::<_,i64>(0))?,1);
            // 升级后首次插入也必须通过同一套触发器发布新检索词。
            let inserted=Record{title:"新插入的 银河礼物".into(),updated:90,..row(9,"lose")};
            rows.push(inserted.clone());save(&mut db,&[inserted])?;
            check_history_parity(&dir.0,&rows,1000,&["银河礼物","9"])?;
            // 同键更新标题和说明：旧索引词消失，新索引词可查，主表序号不变。
            let seq_before:i64=db.query_row("SELECT seq FROM lottery_records WHERE lot='6'",[],|r|r.get(0))?;
            let mut changed=rows[5].clone();changed.title="更新后的 星舰专属标题".into();changed.detail="全新的详细说明".into();changed.updated=500;
            rows[5]=changed.clone();save(&mut db,&[changed])?;
            let seq_after:i64=db.query_row("SELECT seq FROM lottery_records WHERE lot='6'",[],|r|r.get(0))?;
            assert_eq!(seq_before,seq_after);
            check_history_parity(&dir.0,&rows,1000,&["星舰专属","quoted","DETAIL","全新说明","更","全"])?;
            assert_eq!(history(&dir.0,&Query{search:"𐐀".into(),..Default::default()},1000)?.total,0,"old scalar postings must be removed on update");
            assert_eq!(history(&dir.0,&Query{search:"quoted".into(),..Default::default()},1000)?.total,0);
            // 仅状态/电池变化时投影仍需更新，汇总立即反映；FTS 也应继续保留旧文本可查。
            let mut promoted=rows[6].clone();promoted.status="win".into();promoted.info.prize_quality=crate::lottery_info::PrizeQuality::Amount;promoted.info.personal_amount=Some(crate::lottery_info::PersonalAmount::Battery(105));promoted.updated=600;
            rows[6]=promoted.clone();save(&mut db,&[promoted])?;
            check_history_parity(&dir.0,&rows,1000,&["限定礼物","电池红包"])?;
            // 保留期清理主表时触发器同步删除投影及 FTS 倒排，原有中奖保留。
            let time=10_000_000u64;
            assert!(maintenance(&mut db,1,0,time)?>0);
            rows.retain(|row|row.status=="win"||row.end==0);
            assert_eq!(db.query_row("SELECT count(*) FROM lottery_search",[],|r|r.get::<_,i64>(0))?,rows.len() as i64);
            check_history_parity(&dir.0,&rows,time,&["限定礼物","星舰专属","银河礼物","红包"])?;
            assert_eq!(history(&dir.0,&Query{search:"限定礼物".into(),..Default::default()},time)?.total,1);
            assert_eq!(history(&dir.0,&Query{search:"星舰专属".into(),..Default::default()},time)?.total,0);
            check_retired_search_columns(&db,retired_columns)?;
            db.execute_batch("INSERT INTO lottery_search_fts(lottery_search_fts) VALUES('integrity-check')")?;
        }
        Ok(())
    }

    #[test]
    fn history_search_migration_rolls_back_entirely_on_corrupt_legacy_payload()->Result<()> {
        // 第一批确实完成主表/投影写入后，第二批才遇到无法解析的 payload。
        let good=(1..=512).map(|id|row(id,"win")).collect::<Vec<_>>();
        for retired_columns in [false,true] {
            let dir=Sandbox::new();
            old_database(&dir.0,&good)?;
            let raw=Connection::open(dir.0.join("data.db"))?;
            if retired_columns {with_retired_search_columns(&raw)?;}
            raw.execute("INSERT INTO lottery_records(uid,room,kind,lot,status,updated,ends,battery,payload)
                VALUES(?,'7','red','513','lose',513,1,NULL,'{}')",[u64::MAX.to_string()])?;
            drop(raw);
            assert!(open(&dir.0).is_err());
            assert!(!dir.0.join("sqlite-v1.ready").exists());
            let raw=Connection::open(dir.0.join("data.db"))?;
            verify(&raw)?;
            check_retired_search_columns(&raw,retired_columns)?;
            let columns:Vec<String>={
                let mut stmt=raw.prepare("PRAGMA table_info(lottery_records)")?;
                let rows=stmt.query_map([],|r|r.get(1))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            assert_eq!(columns.iter().any(|column|column=="legacy"),retired_columns);
            if retired_columns {
                let changed:i64=raw.query_row("SELECT count(*) FROM lottery_records WHERE legacy<>99 AND lot<>'513'",[],|r|r.get(0))?;
                assert_eq!(changed,0,"first-batch legacy updates must roll back");
            }
            assert!(history_search_schema(&raw)?.is_empty(),"projection tables, indexes, triggers and version must roll back");
            let stored:Vec<String>={
                let mut stmt=raw.prepare("SELECT payload FROM lottery_records ORDER BY seq")?;
                let rows=stmt.query_map([],|r|r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let mut expected=good.iter().map(serde_json::to_string).collect::<serde_json::Result<Vec<_>>>()?;
            expected.push("{}".into());
            assert_eq!(stored,expected);
            raw.execute("UPDATE lottery_records SET payload=? WHERE lot='513'",[serde_json::to_string(&row(513,"lose"))?])?;
            drop(raw);
            let db=open(&dir.0)?;
            assert_eq!(db.query_row("SELECT count(*) FROM lottery_search",[],|r|r.get::<_,i64>(0))?,513);
            assert_eq!(history(&dir.0,&Query{search:"红包".into(),..Default::default()},1000)?.total,513);
            let changed:i64=db.query_row("SELECT count(*) FROM lottery_records WHERE legacy<>0",[],|r|r.get(0))?;
            assert_eq!(changed,0);
            check_retired_search_columns(&db,retired_columns)?;
            db.execute_batch("INSERT INTO lottery_search_fts(lottery_search_fts) VALUES('integrity-check')")?;
        }
        Ok(())
    }

    #[test]
    fn short_search_postings_upgrade_v1_atomically_and_follow_writes()->Result<()> {
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let mut records=vec![Record{title:"Ab𐐀😀火\0尾巴".into(),room:70,..row(62,"lose")},row(6,"win")];
        save(&mut db,&records)?;
        // 模拟仅有既有 FTS 投影的 v1：旧清理触发器还不知道 posting 表。
        db.execute_batch("DROP TRIGGER lottery_records_search_cleanup;
            CREATE TRIGGER lottery_records_search_cleanup AFTER DELETE ON lottery_records BEGIN
                DELETE FROM lottery_search WHERE seq=old.seq;
            END;
            DROP TABLE lottery_search_grams;
            DELETE FROM lottery_search_meta; INSERT INTO lottery_search_meta VALUES(1);")?;
        // 回填失败时连新表及触发器变更也必须回滚，不能发布 version=2。
        db.execute_batch(SEARCH_TABLES)?;
        db.execute_batch("CREATE TRIGGER reject_short_posting BEFORE INSERT ON lottery_search_grams BEGIN
            SELECT RAISE(ABORT,'forced posting failure'); END;")?;
        assert!(ensure_history_search(&mut db).is_err());
        assert_eq!(history_search_version(&db)?,1);
        assert_eq!(db.query_row("SELECT count(*) FROM lottery_search_grams",[],|r|r.get::<_,i64>(0))?,0);
        db.execute_batch("DROP TRIGGER reject_short_posting; DROP TABLE lottery_search_grams;")?;
        ensure_history_search(&mut db)?;
        assert_eq!(history_search_version(&db)?,2);
        check_history_parity(&dir.0,&records,1000,&["A","a","Ab","ab","𐐀","😀火","\0尾","尾巴","70","7","6","62","2"])?;
        let before=db.total_changes();
        ensure_history_search(&mut db)?;
        assert_eq!(db.total_changes(),before,"v2 reopen must not rebuild postings");
        records[0].title="新词".into();
        save(&mut db,&[records[0].clone()])?;
        check_history_parity(&dir.0,&records,1000,&["Ab","𐐀","新","新词","62"])?;
        let orphaned:i64=db.query_row("SELECT count(*) FROM lottery_search_grams WHERE gram='𐐀'",[],|r|r.get(0))?;
        assert_eq!(orphaned,0,"update must remove old scalar postings");
        db.execute("DELETE FROM lottery_records WHERE lot='62'",[])?;
        records.remove(0);
        check_history_parity(&dir.0,&records,1000,&["新","新词","62","6"])?;
        assert_eq!(db.query_row("SELECT count(*) FROM lottery_search_grams g LEFT JOIN lottery_search p ON p.seq=g.seq WHERE p.seq IS NULL",[],|r|r.get::<_,i64>(0))?,0);
        db.execute_batch("INSERT INTO lottery_search_fts(lottery_search_fts) VALUES('integrity-check')")?;
        Ok(())
    }

    #[test]
    fn existing_writable_open_prepares_legacy_database_without_creating_a_new_one()->Result<()> {
        let empty=Sandbox::new();
        assert!(open_existing(&empty.0).is_err());
        assert!(!empty.0.join("data.db").exists(),"missing main database must stay missing");

        let dir=Sandbox::new();
        let rows=[row(1,"win"),row(2,"lose")];
        old_database(&dir.0,&rows)?;
        let db=open_existing(&dir.0)?;
        let mode:String=db.query_row("PRAGMA journal_mode",[],|r|r.get(0))?;
        assert_eq!(mode,"wal");
        assert_eq!(db.query_row("PRAGMA busy_timeout",[],|r|r.get::<_,i64>(0))?,3000);
        assert_eq!(db.query_row("PRAGMA synchronous",[],|r|r.get::<_,i64>(0))?,2);
        assert_eq!(db.query_row("SELECT count(*) FROM lottery_search",[],|r|r.get::<_,i64>(0))?,2);
        let follows:i64=db.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('lottery_follows','follow_extensions','follow_reviews')",[],|r|r.get(0))?;
        assert_eq!(follows,3);
        assert!(!dir.0.join("sqlite-v1.ready").exists(),"existing-only entry must not publish init marker");
        drop(db);
        let reopened=open(&dir.0)?;
        assert!(dir.0.join("sqlite-v1.ready").exists());
        assert_eq!(reopened.query_row("SELECT count(*) FROM lottery_search",[],|r|r.get::<_,i64>(0))?,2);
        Ok(())
    }

    // 手动基准：以旧 v1 表批量造数，再测一次性迁移和同一进程内的新旧查询。
    // 运行示例（msvc-env.cmd 环境）：设置 BILI_HISTORY_BENCH_ROWS 后
    // cargo test benchmark_history_search_projection -- --ignored --nocapture
    #[test]
    #[ignore = "手动运行的历史检索基准；默认测试不创建大库"]
    fn benchmark_history_search_projection() -> Result<()> {
        use std::time::Instant;
        let n:usize=std::env::var("BILI_HISTORY_BENCH_ROWS").ok().and_then(|value|value.parse().ok()).unwrap_or(20_000);
        let dir=Sandbox::new();
        let base=1_750_000_000u64;
        let started=Instant::now();
        {
            let db=Connection::open(dir.0.join("data.db"))?;
            db.execute_batch(LEGACY_V1)?;
            let tx=db.unchecked_transaction()?;
            let mut insert=tx.prepare("INSERT INTO lottery_records(uid,room,kind,lot,status,updated,ends,battery,payload) VALUES(?,?,?,?,?,?,?,?,?)")?;
            for i in 0..n {
                let id=i as u64+1;
                let status=if i%5==0 {"win"} else {"lose"};
                let host=format!("测试主播名称{}",i%200);
                let raw=if i%11==0 {serde_json::json!({"rp_type":3})} else {serde_json::json!({"awards":[{"gift_name":"人气票","num":5}]})};
                let mut record=Record{uid:1,room:1000+(i%200) as u64,updated:base+i as u64,end:base+100_000+i as u64,
                    title:if i%7==0 {"天选 限定礼物".into()} else {"人气红包 免费抽奖 测试".into()},
                    detail:"感谢参与，本场活动已开奖，请核对官方到账记录。".repeat(6),status:status.into(),
                    ..row(id,status)};
                record.info=LotteryInfo::capture("red",&host,&raw);
                record.info.host=host;
                if status=="win" {
                    record.info.prize_quality=crate::lottery_info::PrizeQuality::Amount;
                    record.info.personal_amount=Some(crate::lottery_info::PersonalAmount::Battery(105));
                }
                insert.execute(params![record.uid.to_string(),record.room.to_string(),&record.kind,record.id.to_string(),
                    &record.status,timestamp(record.updated),timestamp(record.end),personal_battery(&record),serde_json::to_string(&record)?])?;
            }
            drop(insert);
            tx.commit()?;
        }
        let seeded=started.elapsed();
        let migrate_started=Instant::now();
        let _db=open(&dir.0)?;
        let migrated=migrate_started.elapsed();
        eprintln!("history-bench rows={n} seed={seeded:?} migrate={migrated:?}");
        let time=base+200_000;
        for search in ["红包","限定","限定礼物","电池红包","主播名称123","不存在稀有词"] {
            // 旧实现：每行对 payload 做多次 json_extract，并在派生标题候选中逐行调用 red_title。
            let legacy=Connection::open_with_flags(dir.0.join("data.db"),OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let mut old=String::from(" WHERE ?1>=0 AND ?2 IS NOT NULL AND (room=?2 OR lot=?2
                OR instr(json_extract(payload,'$.title'),?2)>0 OR instr(json_extract(payload,'$.info.host'),?2)>0
                OR instr(json_extract(payload,'$.info.awards'),?2)>0 OR instr(json_extract(payload,'$.detail'),?2)>0");
            if LotteryInfo::can_match_red_title(search) {
                use rusqlite::functions::FunctionFlags;
                let flags=FunctionFlags::SQLITE_UTF8|FunctionFlags::SQLITE_DETERMINISTIC|FunctionFlags::SQLITE_DIRECTONLY;
                legacy.create_scalar_function("red_title",4,flags,|ctx| {
                    let title=ctx.get::<String>(0)?;
                    let info=LotteryInfo{awards:ctx.get::<Option<String>>(1)?.unwrap_or_default(),
                        intimacy:ctx.get::<Option<bool>>(2)?.unwrap_or_default(),battery:ctx.get::<Option<bool>>(3)?.unwrap_or_default(),..Default::default()};
                    Ok(info.derived_red_title(&title))
                })?;
                old.push_str(" OR (kind='red' AND instr(red_title(json_extract(payload,'$.title'),
                    json_extract(payload,'$.info.awards'),json_extract(payload,'$.info.intimacy'),
                    json_extract(payload,'$.info.battery')),?2)>0)");
            }
            old.push(')');
            let old_started=Instant::now();
            let _:i64=legacy.query_row(&format!("SELECT count(*) FROM lottery_records{old}"),params![timestamp(time),search],|r|r.get(0))?;
            let old_time=old_started.elapsed();
            let query=Query{search:search.into(),limit:300,..Default::default()};
            let mut reader=HistoryReader::default();
            let new_started=Instant::now();
            let result=reader.page(&dir.0,&query,time)?;
            let new_cold=new_started.elapsed();
            // Warm 仅指同一个 Reader/只读连接内连续翻页；另建 Reader 会重新计算汇总，不能计入。
            let page_count=result.total.div_ceil(query.limit);
            let mut next_page_samples=Vec::new();
            let mut next_rows=0usize;
            for page_number in 1..page_count.min(21) {
                let mut next_query=query.clone();
                next_query.page=page_number;
                let next_started=Instant::now();
                let page=reader.page(&dir.0,&next_query,time)?;
                next_page_samples.push(next_started.elapsed());
                next_rows+=page.rows.len();
            }
            next_page_samples.sort_unstable();
            let next_p95=next_page_samples.get(next_page_samples.len().saturating_mul(95).div_ceil(100).saturating_sub(1)).copied();
            eprintln!("history-bench search={search:?} total={} old-summary={old_time:?} new-summary+page={new_cold:?} same-reader-next-pages={} bounded-next-page-p95={next_p95:?} next-rows={next_rows}",
                result.total,next_page_samples.len());
        }
        Ok(())
    }

    #[test]
    fn history_days_use_local_midnights_even_across_dst() -> Result<()> {
        use jiff::civil::date;
        let zone = jiff::tz::TimeZone::posix("EST5EDT,M3.2.0,M11.1.0")?;
        for (day, hours) in [(date(2024, 3, 10), 23), (date(2024, 11, 3), 25)] {
            let noon = zone.to_timestamp(day.at(12, 0, 0, 0))?.as_second();
            let (start, end) = local_days(noon, 1, &zone)?;
            assert_eq!(start, zone.to_timestamp(day.at(0, 0, 0, 0))?.as_second());
            assert_eq!(end - start, hours * 3600);
            let (week, until) = local_days(noon, 7, &zone)?;
            assert_eq!((until, end - week), (end, (6 * 24 + hours) * 3600));
        }
        Ok(())
    }

    #[test]
    fn history_filters_update_totals_across_pages_and_at_midnight() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let zone = jiff::tz::TimeZone::try_system()?;
        let at = zone.to_timestamp(jiff::civil::date(2024, 3, 1).at(12, 0, 0, 0))?.as_second() as u64;
        let (start, end) = local_days(at as i64, 7, &zone)?;
        let (start, end) = (start as u64, end as u64);
        let mut rows = vec![
            Record { updated: start - 1, ..row(1, "lose") },
            Record { updated: start, ..row(2, "win") },
            Record { updated: at, end: end + 100, ..row(3, "joined") },
            Record { updated: at, ..row(4, "uncertain") },
            Record { updated: at, ..row(5, "result_unknown") },
            Record { updated: at, kind: "anchor".into(), ..row(6, "lose") },
            Record { updated: end - 1, ..row(7, "lose") },
            Record { updated: end, ..row(8, "win") },
        ];
        rows[1].info.prize_quality = crate::lottery_info::PrizeQuality::Amount;
        rows[1].info.personal_amount = Some(crate::lottery_info::PersonalAmount::Battery(225));
        save(&mut db, &rows)?;
        let mut reader = HistoryReader::default();
        let mut q = Query { limit: 1, ..Default::default() };
        let all = reader.page(&dir.0, &q, at)?;
        assert_eq!((all.total, all.wins, all.losses, all.joined, all.uncertain, all.unknown), (8, 2, 3, 1, 1, 1));
        assert_eq!(all.next_day, None);
        q.days = 7;
        let week = reader.page(&dir.0, &q, at)?;
        assert_eq!((week.total, week.wins, week.losses, week.joined, week.uncertain, week.unknown), (6, 1, 2, 1, 1, 1));
        // 日期仍按更新时间筛选，但本周入选的第 3 条开奖最晚。
        assert_eq!((week.rows[0].id, week.next_day, week.battery), (3, Some(end), 225));
        q.page = 99;
        let last = reader.page(&dir.0, &q, end - 1)?;
        assert_eq!((last.page, last.rows[0].id, reader.aggregations), (5, 2, 2));
        let tomorrow = reader.page(&dir.0, &q, end)?;
        assert_eq!((tomorrow.battery, tomorrow.wins, reader.aggregations), (0, 1, 3));
        q.kind = Some("red");
        assert_eq!(reader.page(&dir.0, &q, at)?.total, 5);
        q.kind = Some("anchor");
        assert_eq!(reader.page(&dir.0, &q, at)?.total, 1);
        q.status = Some("joined");
        assert_eq!(reader.page(&dir.0, &q, at)?.total, 0);
        q.kind = Some("red");
        q.search = "红包".into();
        let joined = reader.page(&dir.0, &q, at)?;
        assert_eq!((joined.total, joined.joined, joined.rows[0].id), (1, 1, 3));
        q.ended = true;
        assert_eq!(reader.page(&dir.0, &q, at)?.total, 0);
        q.status = None;
        q.wins = true;
        assert_eq!(reader.page(&dir.0, &q, at)?.battery, 225);
        q.days = 1;
        assert_eq!(reader.page(&dir.0, &q, at)?.total, 0);
        Ok(())
    }

    #[test]
    fn room_history_is_exact_across_accounts_pages_summary_and_csv() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let at = 1_720_000_000;
        let room = u64::MAX;
        let mut records = vec![
            Record { room, uid: 1, updated: 1, ..row(1, "win") },
            Record { room, uid: 2, kind: "anchor".into(), updated: at, ..row(2, "lose") },
            Record { room, uid: 3, end: at + 600, updated: at, ..row(3, "joined") },
            Record { room, uid: 4, updated: at, ..row(4, "uncertain") },
            Record { room, uid: 5, updated: at, ..row(5, "result_unknown") },
            Record { room: room - 1, updated: at, title: room.to_string(), ..row(6, "win") },
            Record { room: 7, updated: at, detail: format!("文本含房间 {room}"), ..row(7, "lose") },
        ];
        records[0].info.prize_quality = crate::lottery_info::PrizeQuality::Amount;
        records[0].info.personal_amount = Some(crate::lottery_info::PersonalAmount::Battery(123));
        save(&mut db, &records)?;
        let mut q = Query { room: std::num::NonZeroU64::new(room), limit: 2, ..Default::default() };
        assert!(q.filtered());
        let mut reader = HistoryReader::default();
        let mut ids = Vec::new();
        for page in 0..3 {
            q.page = page;
            let result = reader.page(&dir.0, &q, at)?;
            assert_eq!((result.total, result.wins, result.losses, result.joined, result.uncertain, result.unknown, result.battery),
                (5, 1, 1, 1, 1, 1, 123));
            assert!(result.rows.iter().all(|r| r.room == room));
            ids.extend(result.rows.iter().map(|r| r.id));
        }
        assert_eq!(ids, [3, 2, 4, 5, 1]);
        assert_eq!(reader.aggregations, 1);
        let (path, count) = export_history(&dir.0, &q, at)?;
        let csv = fs::read_to_string(path)?;
        let exported = csv.lines().skip(1).map(|line| line.split(',').nth(3).unwrap().parse::<u64>().unwrap()).collect::<Vec<_>>();
        assert_eq!((count, exported), (ids.len(), ids));
        // 相邻页时切房间也必须重建汇总和游标，不能从上一房间末行继续 seek。
        q.room = std::num::NonZeroU64::new(room - 1);
        q.page = 1;
        let other = reader.page(&dir.0, &q, at)?;
        assert_eq!((other.total, other.page, other.rows[0].id, other.battery), (1, 0, 6, 0));
        assert_eq!(reader.aggregations, 2);
        q.room = None;
        q.page = 0;
        assert!(!q.filtered());
        let all = reader.page(&dir.0, &q, at)?;
        assert_eq!((all.total, all.wins, reader.aggregations), (7, 2, 3));
        q.room = std::num::NonZeroU64::new(room);
        let again = reader.page(&dir.0, &q, at)?;
        assert_eq!((again.total, again.battery, reader.aggregations), (5, 123, 4));
        Ok(())
    }

    #[test]
    fn room_history_combines_dates_kind_status_and_keyword() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let at = 1_720_000_000;
        let mut records = vec![
            Record { room: 12345, updated: at, title: "星舰礼物".into(), ..row(1, "win") },
            Record { room: 12345, updated: 1, title: "星舰礼物".into(), ..row(2, "win") },
            Record { room: 12345, updated: at, title: "星舰礼物".into(), kind: "anchor".into(), ..row(3, "win") },
            Record { room: 12345, updated: at, title: "星舰礼物".into(), ..row(4, "lose") },
            Record { room: 12345, updated: at, title: "别的礼物".into(), ..row(5, "win") },
            Record { room: 123456, updated: at, title: "星舰礼物12345".into(), ..row(6, "win") },
        ];
        records[0].info.prize_quality = crate::lottery_info::PrizeQuality::Amount;
        records[0].info.personal_amount = Some(crate::lottery_info::PersonalAmount::Battery(42));
        save(&mut db, &records)?;
        let mut reader = HistoryReader::default();
        let mut q = Query { room: std::num::NonZeroU64::new(12345), search: "星舰礼物".into(),
            days: 1, kind: Some("red"), status: Some("win"), limit: 1, ..Default::default() };
        // FTS 占用 ?3 时精确房间须绑定下一参数；短词路径也应保持相同交集。
        for keyword in ["星舰礼物", "星", "12345"] {
            q.search = keyword.into();
            let result = reader.page(&dir.0, &q, at)?;
            assert_eq!((result.total, result.rows[0].id), (if keyword == "12345" { 2 } else { 1 }, 1));
            let mut csv = Vec::new();
            assert_eq!(stream_history_csv(&db, &q, at, &mut csv)?, result.total);
        }
        q.search = "星舰礼物".into();
        q.wins = true;
        q.status = Some("lose");
        assert_eq!(reader.page(&dir.0, &q, at)?.battery, 42);
        q.wins = false;
        assert_eq!(reader.page(&dir.0, &q, at)?.rows[0].id, 4);
        Ok(())
    }

    #[test]
    fn history_csv_exports_matching_pages_in_order_and_cleans_up_on_failure() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let at = 1_720_000_000;
        let mut legacy = Record { updated: at, title: "+红包,\"好\"".into(), ..row(11, "win") };
        legacy.info.host = "  =2+2".into();
        legacy.info.prize_quality = crate::lottery_info::PrizeQuality::Amount;
        legacy.detail = "本人获得 6.05 电池，请核对官方到账记录".into();
        save(&mut db, &[
            legacy,
            Record { updated: at, detail: "奖励\r\n核对".into(), ..row(12, "win") },
            Record { updated: at, kind: "anchor".into(), ..row(13, "win") },
            Record { updated: at, ..row(14, "lose") },
            Record { updated: at, title: "无匹配".into(), ..row(15, "win") },
            row(16, "win"),
        ])?;
        let q = Query { kind: Some("red"), search: "红包".into(), wins: true, days: 1, limit: 1, page: 1, ..Default::default() };
        let page = history(&dir.0, &q, at)?;
        assert_eq!((page.total, page.rows[0].id), (2, 12));
        let (path, count) = export_history(&dir.0, &q, page.queried_at)?;
        let content = fs::read_to_string(&path)?;
        assert_eq!(count, page.total);
        assert!(content.starts_with("\u{feff}更新时间,开奖时间"));
        assert!(content.find(",7,11,").unwrap() < content.find(",7,12,").unwrap());
        assert!(content.contains("\"'  =2+2\""));
        assert!(content.contains("\"'+红包,\"\"好\"\"\""));
        assert!(content.contains("\"奖励\r\n核对\""));
        assert!(content.contains(",6.05,是\r\n"));
        assert!(!content.contains(&u64::MAX.to_string()));
        db.execute("UPDATE lottery_records SET payload='{}' WHERE lot='12'", [])?;
        assert!(export_history(&dir.0, &Query::default(), at).is_err());
        assert_eq!(fs::read_dir(dir.0.join("exports"))?.count(), 1);
        assert_eq!(fs::read_to_string(path)?, content);
        Ok(())
    }

    #[test]
    fn sparse_status_pages_skip_newer_unrelated_rows() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let wins = (1..=6).map(|id| row(id, "win")).collect::<Vec<_>>();
        save(&mut db, &wins)?;
        let mut reader = HistoryReader::default();
        let mut query = Query { wins: true, status: Some("lose"), limit: 2, ..Default::default() };
        ROW_STEPS.set(0);
        assert_eq!(reader.page(&dir.0, &query, 100)?.rows, [wins[5].clone(), wins[4].clone()]);
        let baseline = ROW_STEPS.get();
        save(&mut db, &(7..=506).map(|id| row(id, "lose")).collect::<Vec<_>>())?;
        query.wins = false;
        query.status = Some("win");
        ROW_STEPS.set(0);
        let first = reader.page(&dir.0, &query, 100)?;
        assert_eq!(first.total, 6);
        assert!(ROW_STEPS.get() <= baseline * 2);
        query.page = 1;
        assert_eq!(reader.page(&dir.0, &query, 100)?.rows, [wins[3].clone(), wins[2].clone()]);
        query.page = 0;
        assert_eq!(reader.page(&dir.0, &query, 100)?.rows, first.rows);
        Ok(())
    }

    #[test]
    fn historical_draws_do_not_jump_ahead_after_reconciliation() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let mut rows = [16, 25, 24, 0, 25].map(|id| Record { end: id, ..row(id, "ended") });
        rows[3].updated = 23;
        rows[4].id = 26;
        save(&mut db, &rows)?;
        rows[0].updated = 99;
        save(&mut db, &rows[..1])?;
        let mut reader = HistoryReader::default();
        for ended in [false, true] {
            for page in [0, 1, 2, 1, 0] {
                let q = Query { ended, limit: 2, page, ..Default::default() };
                let actual = reader.page(&dir.0, &q, 100)?;
                let expected: &[u64] = match page { 0 => &[25, 26], 1 => &[24, 0], _ => &[16] };
                assert_eq!(actual.rows.iter().map(|r| r.id).collect::<Vec<_>>(), expected);
            }
        }
        Ok(())
    }

    #[test]
    fn adjacent_history_pages_seek_in_both_directions_and_match_offsets() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let mut rows = (1..=2000).map(|id| Record {
            updated: if id <= 50 { u64::MAX - id } else { id % 47 },
            ..row(id, "ended")
        }).collect::<Vec<_>>();
        save(&mut db, &rows)?;
        // 稳定排序保留同秒的写入次序，也覆盖多条时间超出 SQLite 整数上限的记录。
        rows.sort_by_key(|r| std::cmp::Reverse(timestamp(r.updated)));
        let mut query = Query { limit: 20, ..Default::default() };
        let mut reader = HistoryReader::default();
        ROW_STEPS.set(0);
        for page in 0..100 {
            query.page = page;
            let result = reader.page(&dir.0, &query, 100)?;
            assert_eq!(result.total, rows.len());
            assert_eq!(result.rows, rows[page*20..(page+1)*20]);
        }
        let seek_steps = ROW_STEPS.get();
        for page in (0..99).rev() {
            query.page = page;
            let result = reader.page(&dir.0, &query, 100)?;
            assert_eq!(result.rows, rows[page*20..(page+1)*20]);
        }
        assert_eq!((reader.aggregations, reader.offset_rows), (1, 0));

        ROW_STEPS.set(0);
        for page in 0..100 {
            reader.summary.as_mut().unwrap().cursor = None;
            query.page = page;
            let result = reader.page(&dir.0, &query, 100)?;
            assert_eq!(result.rows, rows[page*20..(page+1)*20]);
        }
        assert_eq!(reader.offset_rows, 49_000);
        let nearest_steps = ROW_STEPS.get();
        reader.forward_only = true;
        reader.offset_rows = 0;
        ROW_STEPS.set(0);
        for page in 0..100 {
            reader.summary.as_mut().unwrap().cursor = None;
            query.page = page;
            let result = reader.page(&dir.0, &query, 100)?;
            assert_eq!(result.rows, rows[page*20..(page+1)*20]);
        }
        assert_eq!(reader.offset_rows, 99_000);
        let offset_steps = ROW_STEPS.get();
        eprintln!("2,000 records, 100 pages: seek {seek_steps}, nearest {nearest_steps}, forward {offset_steps} SQLite VM steps");
        assert!(nearest_steps < offset_steps);
        assert!(seek_steps < offset_steps);
        Ok(())
    }

    #[test]
    fn history_tail_handles_ties_refresh_and_adjacent_seeks() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let rows = (1..=11).map(|id| Record { updated: 42, ..row(id, "ended") }).collect::<Vec<_>>();
        save(&mut db, &rows)?;
        let mut reader = HistoryReader::default();
        for (page, expected, cost) in [(usize::MAX, 3usize, 0usize), (2, 2, 0), (2, 2, 2),
                                       (3, 3, 0), (0, 0, 0), (2, 2, 2), (1, 1, 0)] {
            let q = Query { page, limit: 3, ..Default::default() };
            let before = reader.offset_rows;
            let actual = reader.page(&dir.0, &q, 100)?;
            assert_eq!(actual.page, expected);
            assert_eq!(actual.rows, rows[expected*3..((expected+1)*3).min(rows.len())]);
            assert_eq!(reader.offset_rows - before, cost);
        }
        Ok(())
    }

    #[test]
    fn history_cursor_expires_on_filter_size_write_and_hint_boundaries() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let mut rows = (1..=11).map(|id| row(id, "ended")).collect::<Vec<_>>();
        rows.push(Record {
            end: 0,
            updated: 50,
            ..row(12, "found")
        });
        rows.push(Record {
            end: 0,
            updated: 51,
            ..row(13, "skipped")
        });
        save(&mut db, &rows)?;
        let mut reader = HistoryReader::default();
        let mut q = Query {
            ended: true,
            limit: 2,
            ..Default::default()
        };
        let at = HINT_RETENTION_SECONDS + 50;
        let check =
            |reader: &mut HistoryReader, q: &Query, time, total, expected_offset| -> Result<()> {
                let before = reader.offset_rows;
                let actual = reader.page(&dir.0, q, time)?;
                let expected = history(&dir.0, q, time)?;
                assert_eq!((actual.total, actual.page), (total, expected.page));
                assert_eq!(actual.rows, expected.rows);
                assert_eq!(reader.offset_rows - before, expected_offset);
                Ok(())
            };
        check(&mut reader, &q, at - 1, 11, 0)?;
        q.page = 1;
        check(&mut reader, &q, at, 12, 2)?;
        q.page = 2;
        check(&mut reader, &q, at+1, 13, 4)?;
        q.page = 3;
        check(&mut reader, &q, at+2, 13, 0)?;
        q.page = 2;
        q.limit = 3;
        check(&mut reader, &q, at+2, 13, 4)?;
        q.page = 1;
        q.status = Some("ended");
        check(&mut reader, &q, at+2, 11, 3)?;
        save(&mut db, &[row(14, "ended")])?;
        q.page = 2;
        check(&mut reader, &q, at+2, 12, 3)?;
        q.page = 0;
        check(&mut reader, &q, at+2, 12, 0)?;
        q.page = usize::MAX;
        check(&mut reader, &q, at+2, 12, 0)?;
        Ok(())
    }

    #[test]
    fn filtered_pages_reuse_counts_until_commit_or_clock_boundary()->Result<()> {
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let mut reader=HistoryReader::default();
        let mut q=Query{search:"红包".into(),limit:1,..Default::default()};
        let mut rows=(1..=10).map(|id|row(id,"win")).collect::<Vec<_>>();
        rows.push(Record{end:0,updated:1,..row(11,"skipped")});
        rows.push(Record{end:86402,..row(12,"found")});
        save(&mut db,&rows)?;
        // 编号 11 的跳过记录更新时间为 1，排在末尾。
        for (page,expected) in [12,10,9,8,7,6,5,4,3,2].into_iter().enumerate() {
            q.page=page;
            let result=reader.page(&dir.0,&q,86400)?;
            assert_eq!((result.total,result.rows[0].id),(12,expected));
        }
        assert_eq!(reader.aggregations,1);
        q.ended=true;
        for (time,total) in [(86400,10),(86401,11),(86402,12),(86400,10)] {
            assert_eq!(reader.page(&dir.0,&q,time)?.total,total);
        }
        save(&mut db,&[row(13,"win")])?;
        assert_eq!(reader.page(&dir.0,&q,86400)?.total,11);
        q.search="空结果".into();
        assert_eq!(reader.page(&dir.0,&q,86400)?.total,0);
        Ok(())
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
        // 用触发器直接测量实际改写的行及字节数，以免只检查最终状态而漏掉整表重写。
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
    #[test]
    fn expired_backlog_trims_without_new_events_and_preserves_archived_keys() -> Result<()> {
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let mut rows=(1..=1600).map(|id|row(id,"joined")).collect::<Vec<_>>();
        rows.push(Record{end:u64::MAX,..row(1601,"uncertain")});
        save(&mut db,&rows)?;
        let mut ledger=Ledger::open(&dir.0)?;
        let view=Arc::new(Mutex::new(View::default()));
        ledger.attach_view(view.clone());
        let time=100_000;
        assert_eq!(ledger.expire_results(time)?,1600);
        assert_eq!(ledger.rows.len(),1001);
        assert_eq!(ledger.rows,working_set(&db,time)?.0);
        assert_eq!(ledger.lookup(u64::MAX,7,"red",1600)?.unwrap().status,"result_unknown");
        let view=view.lock().unwrap();
        assert_eq!(view.record_total,1601);
        assert_eq!(view.records,ledger.rows);
        Ok(())
    }
    #[test]
    fn working_set_and_ended_page_agree_at_hint_and_draw_boundaries() -> Result<()> {
        use crate::lottery_display::{ordered_panels, RecordPage};
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let time=100_000;
        let cutoff=time-HINT_RETENTION_SECONDS;
        let mut cases=Vec::new();
        for status in ["win","lose","result_unknown","ended","joined","uncertain","skipped","rejected","found","other"] {
            for end in [0,time-1,time,time+1] {
                cases.push(Record{end,updated:cutoff,..row(cases.len() as u64+1,status)});
            }
        }
        let hint=Record{end:0,updated:cutoff+1,..row(50,"found")};
        cases.push(hint.clone());
        cases.push(Record{end:0,updated:cutoff-1,..row(51,"found")});
        let mut rows=cases.clone();
        // 用较新的记录占满固定保留区，使边界样本只能依靠状态和时间进入工作集。
        rows.extend((101..=1100).map(|id|Record{end:time+1,updated:time,..row(id,"found")}));
        save(&mut db,&rows)?;
        let query=Query{ended:true,limit:100,..Default::default()};
        for at in [time-1,time,time+1] {
            let (working,total)=working_set(&db,at)?;
            assert_eq!(total,rows.len());
            let (counts,_)=ordered_panels(&working,at,0,RecordPage::Counts);
            let history=history(&dir.0,&query,at)?;
            assert_eq!(counts.ended_count+total-working.len(),history.total);
            assert_eq!(history.total,rows.iter().filter(|r|r.ended(at)).count());
            for item in &cases {
                assert_eq!(working.contains(item),item.keep_in_working_set(at),"{item:?} at {at}");
                if at<=time {assert_eq!(history.rows.contains(item),item.ended(at));}
            }
        }
        let (before,deadline)=ordered_panels(std::slice::from_ref(&hint),time,1,RecordPage::Counts);
        assert_eq!((before.pending_count,deadline),(1,Some(time+1)));
        let (after,deadline)=ordered_panels(std::slice::from_ref(&hint),time+1,1,RecordPage::Ended);
        assert_eq!((after.ended_count,deadline),(1,None));
        assert_eq!(after.ended[0].timing,"开奖时间未知");
        maintenance(&mut db,1,0,time+200_000)?;
        let restored=Ledger::open(&dir.0)?;
        assert_eq!(restored.lookup(hint.uid,hint.room,&hint.kind,hint.id)?,Some(hint));
        Ok(())
    }
    #[test]
    fn event_entry_reuses_one_lookup_and_rejects_wrong_keys_and_read_errors() -> Result<()> {
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let mut rows=(1..=1100).map(|id|row(id,"ended")).collect::<Vec<_>>();
        rows[0]=Record{end:0,..row(1,"found")};
        save(&mut db,&rows)?;
        let mut ledger=Ledger::open(&dir.0)?;
        let view=Arc::new(Mutex::new(View::default()));
        ledger.attach_view(view.clone());
        assert_eq!(ledger.rows.len(),1000);
        ROW_QUERIES.set(0);
        let mut entry=ledger.entry(u64::MAX,7,"red",1)?;
        assert_eq!(entry.previous(),Some(&rows[0]));
        assert!(entry.put(row(2,"joined")).is_err());
        entry.put(row(1,"uncertain"))?;
        entry.put(row(1,"joined"))?;
        assert_eq!(ROW_QUERIES.get(),1);
        assert_eq!(view.lock().unwrap().record_total,1100);
        assert_eq!(ledger.find(u64::MAX,7,"red",1).unwrap().status,"joined");
        let mut entry=ledger.entry(u64::MAX,7,"red",1101)?;
        assert!(entry.previous().is_none());
        entry.put(row(1101,"skipped"))?;
        assert_eq!(ROW_QUERIES.get(),2);
        assert_eq!(view.lock().unwrap().record_total,1101);
        db.execute("UPDATE lottery_records SET payload='{}' WHERE lot='2'",[])?;
        assert!(ledger.entry(u64::MAX,7,"red",2).is_err());
        assert_eq!(view.lock().unwrap().record_total,1101);
        Ok(())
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
    #[test]
    fn backup_and_history_publication_never_replace_existing_files() -> Result<()> {
        let dir=Sandbox::new();
        let db=open(&dir.0)?;
        let backup=dir.0.join("existing.db");
        let csv=dir.0.join("existing.csv");
        fs::write(&backup,b"other backup")?;
        fs::write(&csv,b"other export")?;
        assert!(backup_to(&db,&backup).is_err());
        assert_eq!(fs::read(&backup)?,b"other backup");
        assert!(!backup.with_extension("partial").try_exists()?);
        assert!(export_history_to(&db,&Query::default(),now(),&csv).is_err());
        assert_eq!(fs::read(&csv)?,b"other export");
        assert!(!csv.with_extension("partial").try_exists()?);
        Ok(())
    }
    #[test]
    fn failed_backup_drops_the_connection_and_only_removes_its_own_partial() -> Result<()> {
        let dir=Sandbox::new();
        let db=open(&dir.0)?;
        let prior=backup(&dir.0)?;
        let bytes=fs::read(&prior)?;
        let output=dir.0.join("blocked.db");
        let partial=output.with_extension("partial");
        fs::create_dir(&output)?; // 文件不能更名为已有目录，迫使最后一步失败。
        let error=backup_to(&db,&output).unwrap_err();
        assert!(error.downcast_ref::<std::io::Error>().is_some());
        assert!(output.is_dir() && !partial.exists());
        assert_eq!(fs::read(&prior)?,bytes);

        let output=dir.0.join("bad-version.db");
        let partial=output.with_extension("partial");
        let other=Connection::open_in_memory()?;
        other.execute_batch("CREATE TABLE unknown(value TEXT)")?;
        assert!(backup_to(&other,&output).unwrap_err().to_string().contains("数据库版本"));
        assert!(!partial.exists() && !output.exists());
        fs::write(&partial,b"another backup")?;
        assert!(backup_to(&db,&output).is_err());
        assert_eq!(fs::read(&partial)?,b"another backup");
        Ok(())
    }
    #[test]
    fn history_search_includes_display_titles_before_count_and_paging() -> Result<()> {
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let mut rows=(1..=10).map(|id|Record{title:"人气红包".into(),..row(id,"ended")}).collect::<Vec<_>>();
        rows[0].info=LotteryInfo::capture("red","",&serde_json::json!({"rp_type":3}));
        rows[0].status="win".into();
        rows[1].info=LotteryInfo::capture("red","",&serde_json::json!({"rp_type":4}));
        rows[2].title="红包".into();
        rows[2].info.awards="电池×1、电池×2".into();
        rows[3].title.clear();
        rows[3].info.awards="亲密度×12".into();
        rows[4].info.awards="电池×2、人气票×1".into();
        rows[5].info.awards="电池×…".into();
        rows[6].info.battery=true;
        rows[6].kind="anchor".into();
        rows[7].info.battery=true;
        rows[7].title="自定义".into();
        rows[8].info.battery=true;
        rows[8].info.awards="亲密度×10".into();
        rows[8].status="found".into();
        rows[8].end=300;
        rows[9].info.awards="0.1折上舰×5".into();
        save(&mut db,&rows)?;
        let mut query=Query{limit:2,search:"电池红包".into(),..Default::default()};
        let ids=|q:&Query| -> Result<Vec<u64>> {Ok(history(&dir.0,q,200)?.rows.iter().map(|r|r.id).collect())};
        assert_eq!(ids(&query)?,[9,3]);
        query.page=usize::MAX;
        let last=history(&dir.0,&query,200)?;
        assert_eq!((last.total,last.wins,last.page),(3,1,1));
        assert_eq!(last.rows,[rows[0].clone()]);
        query.limit=100;
        query.ended=true;
        assert_eq!(ids(&query)?,[3,1]);
        query.ended=false;
        query.wins=true;
        assert_eq!(ids(&query)?,[1]);
        query.wins=false;
        query.search="亲密度红包".into();
        assert_eq!(ids(&query)?,[4,2]);
        query.search="池红".into();
        assert_eq!(ids(&query)?,[9,3,1]);
        query.search="舰长红包".into();
        assert_eq!(ids(&query)?,[10]);
        query.search="人气红包".into();
        assert_eq!(ids(&query)?,[9,10,7,6,5,2,1]);
        query.search="%_".into();
        ROW_QUERIES.set(0);
        let empty=history(&dir.0,&query,200)?;
        assert_eq!((empty.total,empty.wins,empty.battery,empty.legacy_battery_count,empty.page),(0,0,0,0,0));
        assert!(empty.rows.is_empty());
        assert_eq!(ROW_QUERIES.get(),0,"零匹配时不应执行分页查询");
        Ok(())
    }
    #[test]
    fn all_history_counts_all_rows_but_sums_only_winners_across_pages() -> Result<()> {
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let query=Query{limit:1,..Default::default()};
        let empty=history(&dir.0,&query,100)?;
        assert_eq!((empty.total,empty.wins,empty.battery,empty.legacy_battery_count),(0,0,0,0));
        let pending=Record{end:200,..row(3,"found")};
        save(&mut db,std::slice::from_ref(&pending))?;
        let none=history(&dir.0,&query,100)?;
        assert_eq!((none.total,none.wins,none.battery,none.legacy_battery_count),(1,0,0,0));
        let mut legacy=row(1,"win");
        legacy.detail="本人获得 6.05 电池，请核对官方到账记录".into();
        legacy.info.prize_quality=crate::lottery_info::PrizeQuality::Amount;
        let mut structured=row(2,"win");
        structured.info.prize_quality=crate::lottery_info::PrizeQuality::Amount;
        structured.info.personal_amount=Some(crate::lottery_info::PersonalAmount::Battery(100));
        save(&mut db,&[legacy,structured])?;
        let all=history(&dir.0,&query,100)?;
        assert_eq!((all.total,all.wins,all.battery,all.legacy_battery_count),(3,2,705,1));
        assert_eq!(all.rows,[pending]);
        let ended=history(&dir.0,&Query{ended:true,..query},100)?;
        assert_eq!((ended.total,ended.wins,ended.battery,ended.legacy_battery_count),(2,2,705,1));
        Ok(())
    }
    #[test]
    fn personal_battery_uses_winner_units_and_marks_legacy_text_estimates() -> Result<()> {
        use crate::lottery_info::PersonalAmount;
        use crate::lottery_result::{apply, Change};
        use serde_json::json;
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let mut rows=Vec::new();
        for (user,amount) in [
            (json!({"uid":99,"gift_name":"6 电池","gift_num":1}),Some(PersonalAmount::Gift(1))),
            (json!({"uid":99,"award_name":"电池","num":600}),Some(PersonalAmount::Battery(600))),
            (json!({"uid":99,"award_name":"亲密度","count":50}),Some(PersonalAmount::Intimacy(50))),
            (json!([99,"",0,0,false,200]),None),
            (json!({"uid":99,"award_name":"电池"}),None),
        ] {
            let mut item=Record{uid:99,..row(rows.len() as u64+1,"joined")};
            let raw=json!({"winner_info":[user],"total_price":90000});
            assert_eq!(apply(&mut item,&raw),Some(Change::Won));
            assert_eq!(item.info.personal_amount,amount);
            rows.push(item);
        }
        // 同一段展示文字可来自礼物名，也可来自真实电池数量。移除类型信息模拟旧版，再用新证据修正统计。
        assert_eq!(rows[0].detail,rows[1].detail);
        let mut legacy=Record{id:6,updated:6,..rows[0].clone()};
        legacy.info.personal_amount=None;
        rows[1].detail="中奖说明已更新".into();
        rows.push(legacy);
        save(&mut db,&rows)?;
        let query=Query{wins:true,limit:100,..Default::default()};
        let page=history(&dir.0,&query,now())?;
        assert_eq!((page.total,page.battery,page.legacy_battery_count),(6,1200,1));
        assert_eq!(page.rows,rows.into_iter().rev().collect::<Vec<_>>());
        let mut replay=page.rows[0].clone();
        let raw=json!({"winner_info":[{"uid":99,"gift_name":"6 电池","gift_num":1}]});
        assert_eq!(apply(&mut replay,&raw),Some(Change::PrizeUpdated));
        assert_eq!(apply(&mut replay,&raw),None);
        save(&mut db,&[replay])?;
        let page=history(&dir.0,&query,now())?;
        assert_eq!((page.total,page.battery,page.legacy_battery_count),(6,600,0));
        Ok(())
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
    #[test]
    fn submitted_and_prunable_statuses_match_engine_logs_and_retention() -> Result<()> {
        let mut all=std::collections::BTreeSet::new();
        for group in [TERMINAL_STATUSES,AWAITING_STATUSES,HINT_STATUSES.as_slice(),&["rejected","other"][..]] {
            all.extend(group.iter().copied());
        }
        let statuses=all.into_iter().collect::<Vec<_>>();
        assert!(SUBMITTED_STATUSES.iter().all(|status|statuses.contains(status)));
        assert!(PRUNABLE_STATUSES.iter().all(|status|statuses.contains(status)));
        let dir=Sandbox::new();
        let mut db=open(&dir.0)?;
        let rows=statuses.iter().enumerate().map(|(index,status)|Record{
            updated:1,end:1,..row(index as u64+1,status)
        }).collect::<Vec<_>>();
        save(&mut db,&rows)?;
        for (index,status) in statuses.iter().enumerate() {
            let lot=(index+1).to_string();
            let logged:i64=db.query_row("SELECT count(*) FROM operation_logs WHERE lot=?",[&lot],|r|r.get(0))?;
            let expected:i64=if SUBMITTED_STATUSES.contains(status) {1} else {0};
            assert_eq!(logged,expected,"operation log parity for {status}");
        }
        let time=100*86400;
        let removed=maintenance(&mut db,1,0,time)?;
        let expected=statuses.iter().filter(|status|PRUNABLE_STATUSES.contains(*status)).count();
        assert_eq!(removed,expected);
        for (index,status) in statuses.iter().enumerate() {
            let retained=lookup(&db,u64::MAX,7,"red",index as u64+1)?.is_some();
            assert_eq!(retained,!PRUNABLE_STATUSES.contains(status),"retention parity for {status}");
        }
        Ok(())
    }
    #[test]
    fn maintenance_checks_optional_tables_once_per_batch_and_rolls_back() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let rows = (1..=64).map(|id| row(id, "ended")).collect::<Vec<_>>();
        save(&mut db, &rows)?;
        PRUNE_TABLE_QUERIES.set(0);
        assert_eq!(maintenance(&mut db, 1, 0, 2 * 86400)?, rows.len());
        assert_eq!(PRUNE_TABLE_QUERIES.get(), 3);
        assert_eq!(maintenance(&mut db, 1, 0, 2 * 86400)?, 0);
        assert_eq!(PRUNE_TABLE_QUERIES.get(), 3);

        // 下一次事务必须重新识别新增的可选表。删除失败时，抑制记录也必须回滚。
        let next = row(65, "ended");
        save(&mut db, std::slice::from_ref(&next))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS lottery_claims(uid TEXT,room TEXT,kind TEXT,lot TEXT);
            CREATE TRIGGER reject_claim_delete BEFORE DELETE ON lottery_claims
            BEGIN SELECT RAISE(ABORT,'reject claim delete'); END;")?;
        db.execute("INSERT INTO lottery_claims(uid,room,kind,lot) VALUES(?,?,?,?)",
            params![next.uid.to_string(), next.room.to_string(), next.kind, next.id.to_string()])?;
        assert!(maintenance(&mut db, 1, 0, 2 * 86400).unwrap_err().to_string().contains("reject claim delete"));
        assert_eq!(PRUNE_TABLE_QUERIES.get(), 6);
        assert_eq!(db.query_row("SELECT count(*) FROM history_suppressions", [], |r| r.get::<_, usize>(0))?, rows.len());
        assert!(lookup(&db, next.uid, next.room, &next.kind, next.id)?.is_some());
        db.execute_batch("DROP TRIGGER reject_claim_delete")?;
        assert_eq!(maintenance(&mut db, 1, 0, 2 * 86400)?, 1);
        assert_eq!(PRUNE_TABLE_QUERIES.get(), 9);
        assert_eq!(db.query_row("SELECT count(*) FROM lottery_claims", [], |r| r.get::<_, usize>(0))?, 0);
        Ok(())
    }

    #[test]
    fn maintenance_key_indexes_delete_only_pruned_history_and_preserve_live_decisions() -> Result<()> {
        let dir=Sandbox::new();
        drop(open(&dir.0)?);
        let target=row(1,"ended");
        let survivor=row(2,"win");
        let mut target_variant=target.clone();target_variant.title="target variant".into();
        let mut survivor_variant=survivor.clone();survivor_variant.title="survivor variant".into();
        let target_key=sync::Key::of(&target);
        let survivor_key=sync::Key::of(&survivor);
        let data=sync::Data{
            records:vec![target.clone(),target_variant,survivor.clone(),survivor_variant],
            claims:vec![
                sync::ClaimRow{key:target_key.clone(),stage:1,note:"target old".into()},
                sync::ClaimRow{key:target_key.clone(),stage:2,note:"target new".into()},
                sync::ClaimRow{key:survivor_key.clone(),stage:1,note:"survivor old".into()},
                sync::ClaimRow{key:survivor_key.clone(),stage:2,note:"survivor new".into()},
            ],
            ..Default::default()
        };
        sync::apply_components(&dir.0,Some(&data),None)?;
        let mut db=open_existing(&dir.0)?;
        let target_json=serde_json::to_string(&target_key)?;
        let survivor_json=serde_json::to_string(&survivor_key)?;
        let variant_plan:String=db.query_row("EXPLAIN QUERY PLAN DELETE FROM sync_variants WHERE key=?",[&target_json],|r|r.get(3))?;
        let conflict_plan:String=db.query_row("EXPLAIN QUERY PLAN DELETE FROM sync_conflicts WHERE key=?",[&target_json],|r|r.get(3))?;
        assert!(variant_plan.contains("sync_variants_by_key"),"variant cleanup plan: {variant_plan}");
        assert!(conflict_plan.contains("sync_conflicts_by_key"),"conflict cleanup plan: {conflict_plan}");

        // Give each synthetic conflict a canonically valid decision so maintenance can prove
        // that target decisions become orphaned while the survivor mappings remain usable.
        for key in [&target_json,&survivor_json] {
            let ids:Vec<(String,String)>={
                let mut stmt=db.prepare("SELECT id,left_hash FROM sync_conflicts WHERE key=? ORDER BY id")?;
                let rows=stmt.query_map([key],|r|Ok((r.get(0)?,r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            assert!(!ids.is_empty(),"expected synthetic conflicts for {key}");
            for (id,chosen) in ids {
                let supersedes:Vec<String>=Vec::new();
                let event=crate::backup_bundle::hash(&crate::backup_bundle::canonical(&(&id,&chosen,&supersedes))?)?;
                db.execute("INSERT INTO sync_choices(id,chosen,event,supersedes) VALUES(?,?,?,?)",
                    params![id,chosen,event,serde_json::to_string(&supersedes)?])?;
            }
        }
        let survivor_variants:i64=db.query_row("SELECT count(*) FROM sync_variants WHERE key=?",[&survivor_json],|r|r.get(0))?;
        let survivor_conflicts:i64=db.query_row("SELECT count(*) FROM sync_conflicts WHERE key=?",[&survivor_json],|r|r.get(0))?;
        assert!(survivor_variants>0 && survivor_conflicts>0);
        assert_eq!(maintenance(&mut db,1,0,2*86400)?,1);
        assert!(lookup(&db,target.uid,target.room,&target.kind,target.id)?.is_none());
        assert!(lookup(&db,survivor.uid,survivor.room,&survivor.kind,survivor.id)?.is_some());
        assert_eq!(db.query_row("SELECT count(*) FROM lottery_claims WHERE uid=? AND room=? AND kind=? AND lot=?",
            params![target.uid.to_string(),target.room.to_string(),target.kind,target.id.to_string()],|r|r.get::<_,i64>(0))?,0);
        assert_eq!(db.query_row("SELECT count(*) FROM lottery_claims WHERE uid=? AND room=? AND kind=? AND lot=?",
            params![survivor.uid.to_string(),survivor.room.to_string(),survivor.kind,survivor.id.to_string()],|r|r.get::<_,i64>(0))?,1);
        assert_eq!(db.query_row("SELECT count(*) FROM sync_variants WHERE key=?",[&target_json],|r|r.get::<_,i64>(0))?,0);
        assert_eq!(db.query_row("SELECT count(*) FROM sync_conflicts WHERE key=?",[&target_json],|r|r.get::<_,i64>(0))?,0);
        assert_eq!(db.query_row("SELECT count(*) FROM sync_choices c JOIN sync_conflicts f ON f.id=c.id WHERE f.key=?",
            [&survivor_json],|r|r.get::<_,i64>(0))?,survivor_conflicts,
            "survivor conflict-to-decision mappings must remain intact");
        assert_eq!(db.query_row("SELECT count(*) FROM sync_choices c WHERE NOT EXISTS(SELECT 1 FROM sync_conflicts f WHERE f.id=c.id)",[],|r|r.get::<_,i64>(0))?,0,
            "choices for the pruned key must not be orphaned");
        assert_eq!(db.query_row("SELECT count(*) FROM sync_variants WHERE key=?",[&survivor_json],|r|r.get::<_,i64>(0))?,survivor_variants);
        assert_eq!(db.query_row("SELECT count(*) FROM sync_conflicts WHERE key=?",[&survivor_json],|r|r.get::<_,i64>(0))?,survivor_conflicts);
        Ok(())
    }

    #[test]
    fn saved_hosts_batch_preserves_order_duplicates_and_filters_bad_rows() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = open(&dir.0)?;
        let sources = (1..=999).rev().chain([u64::MAX]).collect::<Vec<_>>();
        let mut rooms = sources.iter().map(|&source| RoomSnapshot {
            source, id: source, name: format!("主播 {source}"), live: Some(1), ..Default::default()
        }).collect::<Vec<_>>();
        save_rooms(&mut db, &rooms)?;
        for room in &mut rooms { room.live = None; }
        HOST_QUERIES.set(0);
        assert!(saved_hosts(&db, &[])?.is_empty());
        assert_eq!(HOST_QUERIES.get(), 0);
        let start = std::time::Instant::now();
        assert_eq!(saved_hosts(&db, &sources)?, rooms);
        eprintln!("1,000 hosts restored in {:?}", start.elapsed());
        assert_eq!(HOST_QUERIES.get(), 4);
        db.execute_batch("UPDATE rooms SET room='0' WHERE source='1';
            UPDATE rooms SET room='bad' WHERE source='2';
            UPDATE rooms SET name='   ' WHERE source='3';")?;
        assert_eq!(saved_hosts(&db, &[999,1,1000,2,u64::MAX,3,999])?,
            [rooms[0].clone(), rooms[999].clone(), rooms[0].clone()]);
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
        let saved=saved_hosts(&db,&[3,9])?;
        assert_eq!(saved,vec![RoomSnapshot{source:3,id:10,name:"主播".into(),..Default::default()}]);
        assert!(saved_hosts(&db,&[9])?.is_empty());
        save_medal(&dir.0,7,b"{}",Some(("刷新","{}".into())))?;
        assert!(medal(&dir.0,8)?.is_none());assert_eq!(medal(&dir.0,7)?.unwrap(),b"{}");
        assert_eq!(db.query_row("SELECT count(*) FROM medal_tasks",[],|r|r.get::<_,usize>(0))?,1);Ok(())
    }
}
