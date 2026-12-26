//! 非执行性业务数据合并。完整业务键、内容版本和冲突决定跨设备稳定；不导入取关任务。
use super::*;
use crate::backup_bundle::{canonical, hash, MAX_COMPONENT, MAX_ROWS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(crate) struct Key { pub uid: u64, pub room: u64, pub kind: String, pub lot: u64 }
impl Key {
    pub fn of(row: &Record) -> Self { Self { uid: row.uid, room: row.room, kind: row.kind.clone(), lot: row.id } }
    fn validate_record(&self) -> Result<()> {
        // 旧记录可能保留未知类型；同步包应按原样保留它们，避免一条遗留记录使整包备份失败。
        ensure!(!self.kind.is_empty() && self.kind.chars().count() <= 64
            && !self.kind.chars().any(char::is_control), "同步记录类型无效");
        Ok(())
    }
    fn validate_claim(&self) -> Result<()> {
        ensure!(matches!(self.kind.as_str(), "red"|"anchor"), "同步跟进类型无效");
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimRow { pub key: Key, pub stage: i64, pub note: String }
impl ClaimRow {
    fn validate(&self) -> Result<()> {
        self.key.validate_claim()?;
        ensure!((0..=3).contains(&self.stage), "同步跟进阶段或备注无效");
        super::claims::Claim::validate_note(&self.note)
            .map_err(|_| anyhow::anyhow!("同步跟进阶段或备注无效"))?;
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice { pub id: String, pub chosen: String, pub event: String, pub supersedes: Vec<String> }
impl Choice {
    fn decision(id:String, chosen:String, known:&[Choice])->Result<Self>{
        let supersedes:Vec<_>=known.iter().filter(|c|c.id==id).flat_map(|c|std::iter::once(c.event.clone()).chain(c.supersedes.clone())).collect::<BTreeSet<_>>().into_iter().collect();
        let event=hash(&canonical(&(&id,&chosen,&supersedes))?)?;
        Ok(Self{id,chosen,event,supersedes})
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Data { pub records: Vec<Record>, pub claims: Vec<ClaimRow>, pub choices: Vec<Choice> }
impl Data {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.records.len() <= MAX_ROWS && self.claims.len() <= MAX_ROWS && self.choices.len() <= MAX_ROWS, "同步条目超过10万限制");
        for r in &self.records {
            Key::of(r).validate_record()?;
            ensure!(r.title.len() <= 64*1024 && r.detail.len() <= 256*1024 && canonical(r)?.len() <= 1024*1024, "同步记录内容超限");
            ensure!(!r.status.is_empty() && r.status.len() <= 64 && !r.status.chars().any(char::is_control), "同步记录状态无效");
        }
        for c in &self.claims { c.validate()?; }
        for c in &self.choices {
            ensure!(crate::backup_bundle::valid_hash(&c.id) && crate::backup_bundle::valid_hash(&c.chosen) && c.supersedes.len()<=4096 && c.supersedes.iter().all(|h|crate::backup_bundle::valid_hash(h)) && !c.supersedes.contains(&c.event), "同步冲突决定格式无效");
            ensure!(c.event==hash(&canonical(&(&c.id,&c.chosen,&c.supersedes))?)?,"同步决定因果校验不符");
        }
        ensure!(canonical(self)?.len() <= MAX_COMPONENT, "同步内容超过32 MiB限制"); Ok(())
    }
    /// 以规范内容去重并排序。updated仅作为记录信息保留，不用它决定覆盖顺序。
    pub fn union(&self, other: &Self) -> Result<Self> {
        // 主表与保留版本可能包含同一内容；先有界去重再检查独立版本数量。
        ensure!(self.records.len()<=MAX_ROWS*2 && self.claims.len()<=MAX_ROWS*2 && other.records.len()<=MAX_ROWS*2 && other.claims.len()<=MAX_ROWS*2,"同步输入条目超限");
        let mut records = BTreeMap::new(); let mut claims = BTreeMap::new();
        for r in self.records.iter().chain(&other.records) { records.insert(hash(&canonical(r)?)?, r.clone()); }
        for c in self.claims.iter().chain(&other.claims) { claims.insert(hash(&canonical(c)?)?, c.clone()); }
        let choices: BTreeSet<_> = self.choices.iter().chain(&other.choices).cloned().collect();
        let result = Self { records: records.into_values().collect(), claims: claims.into_values().collect(), choices: choices.into_iter().collect() };
        result.validate()?; Ok(result)
    }
    /// 仅在发布去重后的同步合并结果前预检；不限制本地导出、归档或后续补充冲突决定。
    pub(crate) fn validate_for_publish(&self) -> Result<()> {
        let records = select_variants(None, "record", self.records.iter().map(|r| (Key::of(r), r)), self)?;
        ensure!(self.claims.iter().all(|c| records.contains_key(&c.key)), "跟进没有对应业务记录，拒绝不完整同步");
        select_variants(None, "claim", self.claims.iter().map(|c| (c.key.clone(), c)), self)?;
        Ok(())
    }
}
const SYNC_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS sync_variants(domain TEXT NOT NULL,key TEXT NOT NULL,hash TEXT NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(domain,key,hash)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sync_variants_by_key ON sync_variants(key,domain,hash);
CREATE TABLE IF NOT EXISTS sync_choices(id TEXT NOT NULL,chosen TEXT NOT NULL,event TEXT PRIMARY KEY,supersedes TEXT NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sync_choices_id ON sync_choices(id);
CREATE TABLE IF NOT EXISTS sync_conflicts(id TEXT PRIMARY KEY,domain TEXT NOT NULL,key TEXT NOT NULL,left_hash TEXT NOT NULL,left_payload TEXT NOT NULL,right_hash TEXT NOT NULL,right_payload TEXT NOT NULL,resolved INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sync_conflicts_by_key ON sync_conflicts(key,domain);";
pub(super) fn table(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)", [name], |r| r.get(0))?)
}

/// Add only the key lookup indexes to an existing sync schema.  Unlike
/// `SYNC_SCHEMA`, this does not create optional sync tables while opening a
/// database; it is safe to call from retention maintenance on an older v1 DB.
pub(super) fn ensure_key_indexes(db: &Connection) -> Result<()> {
    if table(db, "sync_variants")? {
        db.execute_batch("CREATE INDEX IF NOT EXISTS sync_variants_by_key ON sync_variants(key,domain,hash);")?;
    }
    if table(db, "sync_conflicts")? {
        db.execute_batch("CREATE INDEX IF NOT EXISTS sync_conflicts_by_key ON sync_conflicts(key,domain);")?;
    }
    Ok(())
}

/// Recover decisions written by older versions before `sync_conflicts` became
/// the authoritative choice mapping.  Export is also used on read-only
/// connections, so recovery is represented in the returned `Data`; a later
/// apply transaction recreates the conflict rows while preserving atomicity.
fn recoverable_orphan_choice_ids(db: &Connection, choices: &[Choice], strict: bool) -> Result<BTreeSet<String>> {
    let has_conflicts = table(db, "sync_conflicts")?;
    let mut orphan_ids = BTreeSet::new();
    if has_conflicts {
        let mut stmt = db.prepare("SELECT s.id FROM sync_choices s
            WHERE NOT EXISTS (SELECT 1 FROM sync_conflicts c WHERE c.id=s.id)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? { orphan_ids.insert(row.get::<_, String>(0)?); }
    } else {
        let mut stmt = db.prepare("SELECT id FROM sync_choices")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? { orphan_ids.insert(row.get::<_, String>(0)?); }
    }
    if orphan_ids.is_empty() { return Ok(BTreeSet::new()); }
    ensure!(orphan_ids.len() <= MAX_ROWS, "孤立同步决定超过10万限制");

    let mut groups: BTreeMap<(String, Key), Vec<String>> = BTreeMap::new();
    let mut stmt = db.prepare("SELECT domain,key,hash FROM sync_variants ORDER BY domain,key,hash")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let domain: String = row.get(0)?;
        ensure!(matches!(domain.as_str(), "record" | "claim"), "同步版本域无效");
        let key: Key = serde_json::from_str(row.get_ref(1)?.as_str()?).context("同步历史版本业务键无法解析")?;
        if domain == "record" { key.validate_record()?; } else { key.validate_claim()?; }
        let stored_hash: String = row.get(2)?;
        ensure!(crate::backup_bundle::valid_hash(&stored_hash), "同步历史版本摘要格式无效");
        groups.entry((domain, key)).or_default().push(stored_hash);
    }

    // Pair enumeration is deliberately bounded.  If the bound is exceeded we
    // cannot prove that an orphan id has a unique origin, so the export fails.
    let mut pair_budget = 0usize;
    let mut matches: BTreeMap<String, BTreeSet<(String, Key, String, String)>> = BTreeMap::new();
    for ((domain, key), hashes) in groups {
        ensure!(hashes.len() <= 256, "孤立同步决定对应历史版本超过256，无法安全恢复");
        let pairs = hashes.len().saturating_mul(hashes.len().saturating_sub(1)) / 2;
        pair_budget = pair_budget.checked_add(pairs).context("孤立同步决定恢复候选数量溢出")?;
        ensure!(pair_budget <= MAX_ROWS, "孤立同步决定恢复候选超过10万限制");
        for i in 0..hashes.len() {
            for j in i + 1..hashes.len() {
                let (a, b) = (&hashes[i], &hashes[j]);
                let id = conflict_id(&domain, &key, a, b)?;
                if orphan_ids.contains(&id) {
                    matches.entry(id).or_default().insert((domain.clone(), key.clone(), a.clone(), b.clone()));
                }
            }
        }
    }
    let mut recoverable = BTreeSet::new();
    for orphan_id in orphan_ids {
        let candidates = matches.get(&orphan_id).cloned().unwrap_or_default();
        if candidates.is_empty() {
            ensure!(!strict, "孤立同步决定无法从历史版本恢复映射");
            continue;
        }
        if candidates.len() != 1 {
            ensure!(!strict, "孤立同步决定映射存在歧义");
            continue;
        }
        let (_, _, left, right) = candidates.into_iter().next().unwrap();
        let mut valid = true;
        for choice in choices.iter().filter(|choice| choice.id == orphan_id) {
            if choice.chosen != left && choice.chosen != right { valid = false; }
        }
        ensure!(!strict || valid, "孤立同步决定所选版本不属于候选冲突");
        if valid { recoverable.insert(orphan_id); }
    }
    Ok(recoverable)
}
fn recover_orphan_choices(db: &Connection, choices: &mut Vec<Choice>) -> Result<()> {
    recoverable_orphan_choice_ids(db, choices, true).map(|_| ())
}
pub(crate) fn export(db: &Connection) -> Result<Data> {
    let mut data = Data::default();
    let has_suppressions=table(db,"history_suppressions")?;
    let raw_records:usize=db.query_row("SELECT count(*) FROM lottery_records",[],|r|r.get(0))?;
    ensure!(raw_records<=MAX_ROWS,"同步记录超过10万限制");
    let record_sql=if has_suppressions {
        "SELECT r.payload,r.uid,r.room,r.kind,r.lot FROM lottery_records r
         WHERE NOT EXISTS (SELECT 1 FROM history_suppressions s WHERE s.uid=r.uid AND s.room=r.room AND s.kind=r.kind AND s.lot=r.lot)
         ORDER BY r.uid,r.room,r.kind,r.lot"
    } else {
        "SELECT payload,uid,room,kind,lot FROM lottery_records ORDER BY uid,room,kind,lot"
    };
    let mut stmt = db.prepare(record_sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let r: Record = serde_json::from_str(row.get_ref(0)?.as_str()?).context("同步导出遇到无效记录")?;
        ensure!((r.uid.to_string(),r.room.to_string(),r.kind.as_str(),r.id.to_string()) == (row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get_ref(3)?.as_str()?,row.get::<_,String>(4)?), "同步记录索引与内容不一致");
        // suppression 已在 SQL 中过滤；不要逐行再回查 marker 表。
        data.records.push(r);
        ensure!(data.records.len() <= MAX_ROWS, "同步记录超过10万限制");
    }
    if table(db,"lottery_claims")? {
        let raw_claims:usize=db.query_row("SELECT count(*) FROM lottery_claims",[],|r|r.get(0))?;
        ensure!(raw_claims<=MAX_ROWS,"跟进条目超过10万限制");
        let claim_sql=if has_suppressions {
            "SELECT c.uid,c.room,c.kind,c.lot,c.stage,c.note FROM lottery_claims c
             WHERE NOT EXISTS (SELECT 1 FROM history_suppressions s WHERE s.uid=c.uid AND s.room=c.room AND s.kind=c.kind AND s.lot=c.lot)
             ORDER BY c.uid,c.room,c.kind,c.lot"
        } else {
            "SELECT uid,room,kind,lot,stage,note FROM lottery_claims ORDER BY uid,room,kind,lot"
        };
        let mut stmt = db.prepare(claim_sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let claim=ClaimRow { key: Key { uid:r.get::<_,String>(0)?.parse()?,room:r.get::<_,String>(1)?.parse()?,kind:r.get(2)?,lot:r.get::<_,String>(3)?.parse()? },stage:r.get(4)?,note:r.get(5)? };
            data.claims.push(claim);
            ensure!(data.claims.len() <= MAX_ROWS, "跟进条目超过10万限制");
        }
    }
    if table(db,"sync_variants")? {
        let raw_variants:usize=db.query_row("SELECT count(*) FROM sync_variants",[],|r|r.get(0))?;
        ensure!(raw_variants<=MAX_ROWS*2,"同步历史版本过多");
        let mut stmt = db.prepare("SELECT domain,key,hash,payload FROM sync_variants ORDER BY domain,key,hash")?;
        let mut rows = stmt.query([])?; let mut count=0;
        while let Some(r) = rows.next()? {
            count+=1; ensure!(count<=MAX_ROWS*2,"同步历史版本过多");
            let domain=r.get_ref(0)?.as_str()?;
            let stored_key=r.get_ref(1)?.as_str()?;
            let stored_hash=r.get_ref(2)?.as_str()?;
            let payload=r.get_ref(3)?.as_str()?;
            match domain {
                "record" => {
                    let value:Record=serde_json::from_str(payload).context("同步记录历史版本无法解析")?;
                    let key=Key::of(&value);key.validate_record()?;
                    let canonical_bytes=canonical(&value)?;
                    ensure!(canonical_bytes==payload.as_bytes(),"同步记录历史版本不是规范序列化");
                    ensure!(hash(&canonical_bytes)?==stored_hash,"同步记录历史版本摘要不匹配");
                    ensure!(serde_json::to_string(&key)?==stored_key,"同步记录历史版本业务键与索引不一致");
                    if !is_suppressed(db,&key)? {data.records.push(value);}
                }
                "claim" => {
                    let value:ClaimRow=serde_json::from_str(payload).context("同步跟进历史版本无法解析")?;
                    value.validate()?;
                    let canonical_bytes=canonical(&value)?;
                    ensure!(canonical_bytes==payload.as_bytes(),"同步跟进历史版本不是规范序列化");
                    ensure!(hash(&canonical_bytes)?==stored_hash,"同步跟进历史版本摘要不匹配");
                    ensure!(serde_json::to_string(&value.key)?==stored_key,"同步跟进历史版本业务键与索引不一致");
                    if !is_suppressed(db,&value.key)? {data.claims.push(value);}
                }
                _ => anyhow::bail!("同步版本域无效"),
            }
        }
    }
    if table(db,"sync_choices")? {
        let choices:usize=db.query_row("SELECT count(*) FROM sync_choices",[],|r|r.get(0))?;
        ensure!(choices<=MAX_ROWS,"同步冲突决定超过10万限制");
        let mut stmt = db.prepare("SELECT s.id,s.chosen,s.event,s.supersedes FROM sync_choices s
            ORDER BY s.id,s.event")?;
        let mut rows=stmt.query([])?;
        while let Some(r)=rows.next()? { data.choices.push(Choice{id:r.get(0)?,chosen:r.get(1)?,event:r.get(2)?,supersedes:serde_json::from_str(&r.get::<_,String>(3)?)?}); }
        recover_orphan_choices(db, &mut data.choices)?;
    }
    data.union(&Data::default())
}
pub(super) fn prune_orphan_choices(db:&Connection)->Result<usize> {
    if !table(db,"sync_choices")? { return Ok(0); }
    let mut stmt=db.prepare("SELECT id,chosen FROM sync_choices")?;
    let mut rows=stmt.query([])?; let mut ids=BTreeSet::new(); let mut choices=Vec::new();
    while let Some(row)=rows.next()? {
        let id:String=row.get(0)?; let chosen:String=row.get(1)?;
        ids.insert(id.clone()); choices.push(Choice{id,chosen,event:String::new(),supersedes:Vec::new()});
    }
    let recoverable=recoverable_orphan_choice_ids(db,&choices,false)?;
    let has_conflicts=table(db,"sync_conflicts")?;
    let mut removed=0;
    for id in ids {
        if recoverable.contains(&id) { continue; }
        removed += if has_conflicts {
            db.execute("DELETE FROM sync_choices WHERE id=? AND NOT EXISTS
                (SELECT 1 FROM sync_conflicts c WHERE c.id=sync_choices.id)",[id])?
        } else { db.execute("DELETE FROM sync_choices WHERE id=?",[id])? };
    }
    Ok(removed)
}
fn is_suppressed(db:&Connection,key:&Key)->Result<bool> {
    if !table(db,"history_suppressions")? {return Ok(false);}
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM history_suppressions WHERE uid=? AND room=? AND kind=? AND lot=?)",
        params![key.uid.to_string(),key.room.to_string(),key.kind,key.lot.to_string()],|r|r.get(0))?)
}
#[derive(Clone, Debug, Default)]
pub(crate) struct Summary { pub inserted: usize, pub changed: usize, pub conflicts: usize, pub rollback: Option<PathBuf> }
#[derive(Clone)]
pub(crate) struct Conflict { pub id:String, pub domain:String, pub key:Key, pub left:String, pub right:String, pub left_hash:String, pub right_hash:String }
fn conflict_id(domain:&str, key:&Key, a:&str, b:&str)->Result<String> { hash(&canonical(&(domain,key,a,b))?) }
fn choices_for(data:&Data,id:&str,a:&str,b:&str)->Option<String> {
    let replaced:BTreeSet<_>=data.choices.iter().filter(|c|c.id==id).flat_map(|c|c.supersedes.iter()).collect();
    let choices:BTreeSet<_> = data.choices.iter().filter(|c|c.id==id && !replaced.contains(&c.event) && (c.chosen==a || c.chosen==b)).map(|c|c.chosen.clone()).collect();
    (choices.len()==1).then(||choices.into_iter().next().unwrap())
}
// 发布预检与本机应用共用每键版本、每域冲突对预算及因果决定规则；仅后者写入事务。
fn select_variants<T:Serialize + Clone>(db:Option<&Connection>, domain:&str, values:impl Iterator<Item=(Key,T)>, data:&Data)->Result<BTreeMap<Key,T>> {
    let mut groups:BTreeMap<Key,BTreeMap<String,T>>=BTreeMap::new();
    for (key,value) in values {
        let bytes=canonical(&value)?; let h=hash(&bytes)?;
        if let Some(db)=db {
            db.execute("INSERT OR IGNORE INTO sync_variants(domain,key,hash,payload) VALUES(?,?,?,?)",params![domain,serde_json::to_string(&key)?,h,std::str::from_utf8(&bytes)?])?;
        }
        groups.entry(key).or_default().insert(h,value);
    }
    let mut chosen=BTreeMap::new();let mut pair_budget=0usize;
    for (key, variants) in groups {
        let all:Vec<_>=variants.keys().collect();
        ensure!(all.len() <= 256,"同一业务键历史版本超过256，请先保留完整副本并处理历史归档");
        pair_budget=pair_budget.checked_add(all.len()*all.len().saturating_sub(1)/2).context("同步冲突数量溢出")?;
        ensure!(pair_budget<=MAX_ROWS,"同步冲突历史超过10万项，请先保留副本并处理历史归档");
        // 预检只需知道业务键是否存在。总版本数未超候选上限时无需枚举冲突。
        const MAX_CANDIDATES:usize=64;
        if db.is_none() && all.len()<=MAX_CANDIDATES {
            chosen.insert(key,variants[all[0]].clone());
            continue;
        }
        let mut candidates: BTreeSet<String> = variants.keys().cloned().collect();
        for i in 0..all.len() { for j in i+1..all.len() {
            let (a,b)=(all[i],all[j]); let id=conflict_id(domain,&key,a,b)?;
            let decided=choices_for(data,&id,a,b);
            if let Some(winner)=&decided { candidates.remove(if winner==a {b} else {a}); }
            if let Some(db)=db {
                db.execute("INSERT INTO sync_conflicts(id,domain,key,left_hash,left_payload,right_hash,right_payload,resolved) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET resolved=excluded.resolved",params![id,domain,serde_json::to_string(&key)?,a,serde_json::to_string(&variants[a])?,b,serde_json::to_string(&variants[b])?,decided.is_some()])?;
            }
        }}
        // 互相矛盾的跨设备决定不以时钟选择：保留可见冲突并选稳定摘要。
        if candidates.is_empty() {
            candidates=variants.keys().cloned().collect();
            if let Some(db)=db { db.execute("UPDATE sync_conflicts SET resolved=0 WHERE domain=? AND key=?",params![domain,serde_json::to_string(&key)?])?; }
        }
        ensure!(candidates.len()<=MAX_CANDIDATES,"同一业务键未解决版本超过{MAX_CANDIDATES}；本次未应用，请先在冲突列表明确解决已有冲突后重试");
        let best = candidates.into_iter().max_by_key(|h| {
            let value=serde_json::to_value(&variants[h]).unwrap_or_default();
            let status=value.get("status").and_then(|v|v.as_str()).unwrap_or("");
            let strength=if domain=="record" { if status=="win"{3}else if status=="uncertain"{2}else if crate::record::SUBMITTED_STATUSES.contains(&status){1}else{0} }else{0};
            (strength,h.clone())
        }).context("同步版本为空")?;
        chosen.insert(key,variants[&best].clone());
    }
    Ok(chosen)
}
fn apply_tx(db:&Connection, data:&Data, medals:Option<&Json>, fail_after:Option<usize>)->Result<Summary> {
    let latest=export(db)?; let merged=latest.union(data)?;
    db.execute_batch(SYNC_SCHEMA)?;
    let mut records_input=Vec::new();
    for row in &merged.records {if !is_suppressed(db,&Key::of(row))? {records_input.push(row.clone());}}
    let mut claims_input=Vec::new();
    for claim in &merged.claims {if !is_suppressed(db,&claim.key)? {claims_input.push(claim.clone());}}
    let records=select_variants(Some(db),"record",records_input.into_iter().map(|r|(Key::of(&r),r)),&merged)?;
    let claims=select_variants(Some(db),"claim",claims_input.into_iter().map(|c|(c.key.clone(),c)),&merged)?;
    for choice in &merged.choices { db.execute("INSERT OR IGNORE INTO sync_choices VALUES(?,?,?,?)",params![choice.id,choice.chosen,choice.event,serde_json::to_string(&choice.supersedes)?])?; }
    // 决定没有对应冲突行时已失去业务含义；清理它也避免抑制后的孤立决定占满上限。
    prune_orphan_choices(db)?;
    let mut summary=Summary::default();
    for (index,(key,row)) in records.iter().enumerate() {
        let old=super::lookup(db,key.uid,key.room,&key.kind,key.lot)?;
        if old.as_ref()!=Some(row) {
            // 专用入口不创建operation_logs，也不保存lottery_follows等可执行授权。
            write_sync_row(db,row)?;
            if old.is_some(){summary.changed+=1;}else{summary.inserted+=1;}
        }
        if fail_after.is_some_and(|n|index+1==n) {anyhow::bail!("测试注入：同步处理中断");}
    }
    super::claims::ensure_schema(db)?;
    for (key,c) in claims {
        ensure!(records.contains_key(&key),"跟进没有对应业务记录，拒绝不完整同步");
        db.execute("INSERT INTO lottery_claims VALUES(?,?,?,?,?,?) ON CONFLICT(uid,room,kind,lot) DO UPDATE SET stage=excluded.stage,note=excluded.note WHERE stage<>excluded.stage OR note<>excluded.note",params![key.uid.to_string(),key.room.to_string(),key.kind,key.lot.to_string(),c.stage,c.note])?;
    }
    if let Some(medals)=medals { import_medals(db,medals)?; }
    summary.conflicts=db.query_row("SELECT count(*) FROM sync_conflicts WHERE resolved=0",[],|r|r.get(0))?;
    Ok(summary)
}
fn write_sync_row(db:&Connection,row:&Record)->Result<()> {
    let (uid,room,lot)=(row.uid.to_string(),row.room.to_string(),row.id.to_string());
    let battery=super::personal_battery(row);let legacy=battery.is_some() && row.info.personal_amount.is_none();
    let (updated,ends)=(super::timestamp(row.updated),super::timestamp(row.end));
    let seq:i64=db.query_row("INSERT INTO lottery_records(uid,room,kind,lot,status,updated,ends,battery,legacy,payload) VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(uid,room,kind,lot) DO UPDATE SET status=excluded.status,updated=excluded.updated,ends=excluded.ends,battery=excluded.battery,legacy=excluded.legacy,payload=excluded.payload RETURNING seq",params![uid,room,row.kind,lot,row.status,updated,ends,battery,legacy,serde_json::to_string(row)?],|r|r.get(0))?;
    super::save_projection(db,seq,&super::SearchProjection::new(row,&room,&lot,battery,legacy,updated,ends))
}
pub(crate) fn apply_components(dir:&Path, data:Option<&Data>, medals:Option<&Json>)->Result<Summary> {
    if let Some(data)=data{data.validate()?;}
    if let Some(medals)=medals{validate_medals(medals)?;}
    let mut db=super::open_existing(dir)?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 在锁内重新导出本机状态，计划生成以后新增的跟进不会被远端旧版本覆盖。
    let summary=if let Some(data)=data {apply_tx(&tx,data,medals,None)?}else{
        // 缺失记录组件不能重新合并本机旧版本，尤其不能改变后来正常编辑的跟进。
        if let Some(medals)=medals{import_medals(&tx,medals)?;}
        Summary::default()
    };
    tx.commit()?; Ok(summary)
}
pub(crate) fn apply(dir:&Path,data:&Data)->Result<Summary> {
    data.validate()?;
    let rollback=super::backup(dir).context("同步前创建完整回滚副本失败")?;
    let mut summary=apply_components(dir,Some(data),None)?; summary.rollback=Some(rollback); Ok(summary)
}
pub(crate) fn conflicts(dir:&Path, page:usize)->Result<(Vec<Conflict>,usize)> {
    let db=super::read_only(dir)?;
    if !table(&db,"sync_conflicts")?{return Ok((Vec::new(),0));}
    let total:usize=db.query_row("SELECT count(*) FROM sync_conflicts WHERE resolved=0",[],|r|r.get(0))?;
    let mut stmt=db.prepare("SELECT id,domain,key,left_payload,right_payload,left_hash,right_hash FROM sync_conflicts WHERE resolved=0 ORDER BY id LIMIT 8 OFFSET ?")?;
    let mut rows=stmt.query([page.min(total.saturating_sub(1)/8)*8])?; let mut result=Vec::new();
    while let Some(r)=rows.next()?{result.push(Conflict{id:r.get(0)?,domain:r.get(1)?,key:serde_json::from_str(&r.get::<_,String>(2)?)?,left:r.get(3)?,right:r.get(4)?,left_hash:r.get(5)?,right_hash:r.get(6)?});}
    Ok((result,total))
}
pub(crate) fn resolve(dir:&Path, expected:&Conflict, right:bool)->Result<Summary> {
    let rollback=super::backup(dir).context("处理冲突前创建完整回滚副本失败")?;
    let mut db=super::open_existing(dir)?; let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut data=export(&tx)?;
    let chosen=if right{&expected.right_hash}else{&expected.left_hash};
    ensure!(conflict_id(&expected.domain,&expected.key,&expected.left_hash,&expected.right_hash)?==expected.id,"冲突身份无效");
    data.choices.push(Choice::decision(expected.id.clone(),chosen.clone(),&data.choices)?);
    // 因果取代信息随同步传播；旧远端决定重放仍被这次明确选择取代。
    tx.execute_batch(SYNC_SCHEMA)?;
    let matching:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sync_conflicts WHERE id=? AND left_hash=? AND right_hash=? AND resolved=0)",params![expected.id,expected.left_hash,expected.right_hash],|r|r.get(0))?;
    ensure!(matching,"冲突已变化，请刷新后重新选择");
    let mut summary=apply_tx(&tx,&data,None,None)?;tx.commit()?;summary.rollback=Some(rollback);Ok(summary)
}
/// 正常用户编辑是新的因果修订。它在claims保存事务内执行，不使用设备时钟或绕过旧值校验。
pub(crate) fn record_claim_edit(db:&Connection,record:&Record,draft:&super::claims::Claim)->Result<()> {
    let key=Key::of(record);
    let new=ClaimRow{key:key.clone(),stage:draft.stage as i64,note:draft.note.clone()};
    let bytes=canonical(&new)?;let chosen=hash(&bytes)?;
    new.validate()?;
    // 局部编辑只查看目标业务键。建立索引也覆盖第一次编辑已有数据库的情况。
    db.execute_batch(SYNC_SCHEMA)?;
    let serialized_key=serde_json::to_string(&key)?;
    let mut variants=BTreeMap::<String,ClaimRow>::new();
    {
        let mut stmt=db.prepare("SELECT hash,payload FROM sync_variants WHERE domain='claim' AND key=? ORDER BY hash")?;
        let mut rows=stmt.query([&serialized_key])?;
        while let Some(row)=rows.next()? {
            let stored_hash:String=row.get(0)?;
            let payload:String=row.get(1)?;
            let value:ClaimRow=serde_json::from_str(&payload).context("目标跟进历史版本无法解析")?;
            value.validate()?;
            ensure!(value.key==key,"目标跟进历史版本业务键不匹配");
            let canonical_bytes=canonical(&value)?;
            ensure!(canonical_bytes==payload.as_bytes(),"目标跟进历史版本不是规范序列化");
            ensure!(hash(&canonical_bytes)?==stored_hash,"目标跟进历史版本摘要不匹配");
            variants.insert(stored_hash,value);
            ensure!(variants.len()<=256,"同一业务键历史版本超过256，本次跟进未保存");
        }
    }
    variants.entry(chosen.clone()).or_insert(new);
    ensure!(variants.len()<=256,"同一业务键历史版本超过256，本次跟进未保存");
    for old in variants.keys().filter(|old|*old!=&chosen) {
        let (a,b)=if old< &chosen{(old,&chosen)}else{(&chosen,old)};
        let id=conflict_id("claim",&key,a,b)?;
        let known=choices_for_id(db,&id)?;
        let decision=Choice::decision(id.clone(),chosen.clone(),&known)?;
        ensure!(decision.supersedes.len()<=4096,"此冲突因果历史超过4096，本次跟进未保存");
        db.execute("INSERT OR IGNORE INTO sync_choices VALUES(?,?,?,?)",params![decision.id,decision.chosen,decision.event,serde_json::to_string(&decision.supersedes)?])?;
        // 本机编辑产生的决定同样需要业务键映射，避免在下一次导出/保留期清理中被当作孤立决定。
        db.execute("INSERT INTO sync_conflicts(id,domain,key,left_hash,left_payload,right_hash,right_payload,resolved)
            VALUES(?,'claim',?,?,?,?,?,1) ON CONFLICT(id) DO UPDATE SET resolved=1",
            params![id,serialized_key,a,serde_json::to_string(&variants[a])?,b,serde_json::to_string(&variants[b])?])?;
    }
    db.execute("INSERT OR IGNORE INTO sync_variants(domain,key,hash,payload) VALUES('claim',?,?,?)",params![serialized_key,chosen,std::str::from_utf8(&bytes)?])?;
    Ok(())
}

fn choices_for_id(db:&Connection,id:&str)->Result<Vec<Choice>> {
    let mut stmt=db.prepare("SELECT id,chosen,event,supersedes FROM sync_choices WHERE id=? ORDER BY event")?;
    let mut rows=stmt.query([id])?;
    let mut choices=Vec::new();
    while let Some(row)=rows.next()? {
        let choice=Choice{id:row.get(0)?,chosen:row.get(1)?,event:row.get(2)?,supersedes:serde_json::from_str(&row.get::<_,String>(3)?)?};
        ensure!(crate::backup_bundle::valid_hash(&choice.id) && crate::backup_bundle::valid_hash(&choice.chosen) && crate::backup_bundle::valid_hash(&choice.event),"目標冲突决定摘要格式无效");
        ensure!(choice.supersedes.len()<=4096 && choice.supersedes.iter().all(|h|crate::backup_bundle::valid_hash(h)) && !choice.supersedes.contains(&choice.event),"目标冲突因果历史格式无效");
        ensure!(choice.event==hash(&canonical(&(&choice.id,&choice.chosen,&choice.supersedes))?)?,"目标冲突决定因果校验不符");
        choices.push(choice);
    }
    Ok(choices)
}

/// 缓存和摘要仅用于本机展示，不包含任何关注授权或待执行请求。
#[derive(Serialize,Deserialize)]
struct PortableCache {
    uid:u64,medals:Vec<crate::medal::Medal>,selected:BTreeSet<u64>,selection_saved:bool,last_message:String,
    #[serde(default)] sync_details:bool,#[serde(default)] auto_like:bool,#[serde(default)] refreshed_at:u64,
}
fn portable_cache(bytes:&[u8],uid:u64)->Result<Vec<u8>> {
    ensure!(bytes.len()<=8*1024*1024,"勋章缓存超限");
    let mut cache:PortableCache=serde_json::from_slice(bytes).map_err(|_|anyhow::anyhow!("勋章缓存格式无效"))?;
    ensure!(uid>0 && cache.uid==uid && cache.medals.len()<=5000,"勋章缓存账号或数量无效");
    let mut anchors=BTreeSet::new();
    for medal in &mut cache.medals {
        ensure!(medal.anchor>0 && anchors.insert(medal.anchor),"勋章主播无效或重复");
        ensure!(medal.name.len()<=4096 && medal.medal_name.len()<=4096 && medal.avatar_url.len()<=8192 && medal.note.len()<=64*1024,"勋章内容超限");
        medal.live=None;medal.note.clear();
    }
    cache.medals.sort_by_key(|m|m.anchor);
    cache.selected.clear();cache.selection_saved=true;cache.last_message.clear();cache.sync_details=false;cache.auto_like=false;
    canonical(&cache)
}
fn portable_stats(text:&str)->Result<String>{
    let value:Json=serde_json::from_str(text).map_err(|_|anyhow::anyhow!("勋章摘要格式无效"))?;
    let mut clean=serde_json::Map::new();
    for key in ["done","total","ok","skipped","failed","sent","accepted","rejected","confirmed","missing_room","missing_task","already_done"] {
        if let Some(v)=value.get(key){ensure!(v.as_u64().is_some(),"勋章摘要计数无效");clean.insert(key.into(),v.clone());}
    }
    if let Some(kind)=value.get("write_kind") {ensure!(kind.as_str().is_some_and(|s|matches!(s,""|"点赞"|"弹幕"|"打卡")),"勋章摘要种类无效");clean.insert("write_kind".into(),kind.clone());}
    Ok(serde_json::to_string(&clean)?)
}
pub(crate) fn export_medals(db:&Connection)->Result<Json> {
    let mut caches=Vec::new();
    let mut stmt=db.prepare("SELECT uid,payload FROM medal_cache ORDER BY uid LIMIT 100001")?;
    let mut rows=stmt.query([])?;
    use base64::Engine as _;
    while let Some(r)=rows.next()? {
        let uid=r.get::<_,String>(0)?;
        let payload=portable_cache(&r.get::<_,Vec<u8>>(1)?,uid.parse()?)?;
        caches.push(json!({"uid":r.get::<_,String>(0)?,"payload":base64::engine::general_purpose::STANDARD.encode(payload)}));
        ensure!(caches.len()<=MAX_ROWS,"勋章缓存条目过多");
    }
    let mut tasks=Vec::new();
    let mut stmt=db.prepare("SELECT at,uid,action,stats FROM medal_tasks ORDER BY at,uid,action,stats LIMIT 100001")?;
    let mut rows=stmt.query([])?;
    while let Some(r)=rows.next()? {tasks.push(json!({"at":r.get::<_,i64>(0)?,"uid":r.get::<_,String>(1)?,"action":r.get::<_,String>(2)?,"stats":portable_stats(&r.get::<_,String>(3)?)?}));ensure!(tasks.len()<=MAX_ROWS,"勋章摘要过多");}
    let value=json!({"caches":caches,"tasks":tasks});validate_medals(&value)?;Ok(value)
}
pub(crate) fn validate_medals(v:&Json)->Result<()> {
    use base64::Engine as _;
    ensure!(v.as_object().is_some_and(|o|o.len()==2),"勋章组件结构无效");
    for name in ["caches","tasks"] {ensure!(v[name].as_array().is_some_and(|a|a.len()<=MAX_ROWS),"勋章组件条目无效");}
    let mut accounts=BTreeSet::new();
    for c in v["caches"].as_array().unwrap() {
        ensure!(c.as_object().is_some_and(|o|o.len()==2),"勋章缓存组件含未知字段");
        let uid=c["uid"].as_str().context("勋章账号无效")?.parse::<u64>()?;
        ensure!(accounts.insert(uid),"勋章账号重复");
        let payload=base64::engine::general_purpose::STANDARD.decode(c["payload"].as_str().context("勋章缓存无效")?).map_err(|_|anyhow::anyhow!("勋章缓存编码无效"))?;
        let safe=portable_cache(&payload,uid)?;
        ensure!(canonical(&serde_json::from_slice::<Json>(&payload)?)?==safe,"勋章缓存包含执行授权或未知字段，拒绝导入");
    }
    for t in v["tasks"].as_array().unwrap() {
        ensure!(t["at"].as_i64().is_some() && t["uid"].as_str().is_some_and(|s|s.parse::<u64>().is_ok()) && t["action"].as_str().is_some_and(|s|s.len()<=128) && t["stats"].as_str().is_some_and(|s|s.len()<=64*1024),"勋章摘要无效");
        ensure!(t.as_object().is_some_and(|o|o.len()==4),"勋章摘要含未知字段");
        ensure!(portable_stats(t["stats"].as_str().unwrap())?==t["stats"].as_str().unwrap(),"勋章摘要含未知字段");
    }
    canonical(v)?;Ok(())
}
fn import_medals(db:&Connection,v:&Json)->Result<()> {
    use base64::Engine as _;
    validate_medals(v)?;
    for c in v["caches"].as_array().unwrap() {
        let payload=base64::engine::general_purpose::STANDARD.decode(c["payload"].as_str().unwrap())?;
        // 已有本机缓存保留；缓存差异不触发网络刷新或任何平台操作。
        db.execute("INSERT OR IGNORE INTO medal_cache(uid,payload) VALUES(?,?)",params![c["uid"].as_str().unwrap(),payload])?;
    }
    for t in v["tasks"].as_array().unwrap() {
        db.execute("INSERT INTO medal_tasks(at,uid,action,stats) SELECT ?1,?2,?3,?4 WHERE NOT EXISTS(SELECT 1 FROM medal_tasks WHERE at=?1 AND uid=?2 AND action=?3 AND stats=?4)",params![t["at"].as_i64().unwrap(),t["uid"].as_str().unwrap(),t["action"].as_str().unwrap(),t["stats"].as_str().unwrap()])?;
    }
    Ok(())
}

#[cfg(test)]
#[path="backup_sync_tests.rs"]
mod tests;

#[cfg(test)]
#[test]
fn backup_sync_publish_preflight_counts_distinct_unresolved_versions_and_pair_budget() -> Result<()> {
    let record = Record {
        uid: 1, room: 2, kind: "red".into(), id: 3, title: "奖品".into(),
        status: "win".into(), detail: String::new(), end: 1, updated: 2, info: Default::default(),
    };
    let key = Key::of(&record);
    let claims: Vec<_> = (0..257).map(|n| ClaimRow { key: key.clone(), stage: 2, note: n.to_string() }).collect();
    let mut data = Data { records: vec![record.clone()], claims: claims[..65].to_vec(), ..Default::default() };
    assert!(data.validate_for_publish().unwrap_err().to_string().contains("超过64"));
    let mut pair = [hash(&canonical(&claims[0])?)?, hash(&canonical(&claims[1])?)?];
    pair.sort();
    let id = conflict_id("claim", &key, &pair[0], &pair[1])?;
    data.choices.push(Choice::decision(id, pair[0].clone(), &[])?);
    data.validate_for_publish()?;
    data.claims = claims;
    assert!(data.validate_for_publish().unwrap_err().to_string().contains("超过256"));
    let mut many = Data::default();
    for id in 0..50 {
        for updated in 0..64 { many.records.push(Record { id, updated, ..record.clone() }); }
    }
    assert!(many.validate_for_publish().unwrap_err().to_string().contains("超过10万"));
    Ok(())
}
