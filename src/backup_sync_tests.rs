use super::*;
use crate::backup_bundle as bundle;
use crate::webdav::tests::Sandbox;
use std::{fs, sync::atomic::Ordering};

fn row(uid:u64,id:u64,status:&str)->Record {
    Record { uid,room:42,kind:"red".into(),id,title:format!("同步奖品{id}"),status:status.into(),detail:String::new(),end:1,updated:1,info:Default::default() }
}
fn claim_win(uid:u64)->Record { Record { kind:"anchor".into(), ..row(uid,1,"win") } }
fn setup()->Sandbox {let dir=Sandbox::new();drop(crate::database::open(&dir.0).unwrap());dir}
fn count(dir:&Path,table:&str)->usize {
    let db=super::super::read_only(dir).unwrap();db.query_row(&format!("SELECT count(*) FROM {table}"),[],|r|r.get(0)).unwrap()
}
#[test]
fn backup_sync_keeps_legacy_record_kinds_in_export_and_bundle() {
    let dir=setup();
    let mut db=crate::database::open_existing(&dir.0).unwrap();
    let legacy=Record{ kind:"legacy".into(), ..row(7,1,"found") };
    crate::database::save(&mut db,std::slice::from_ref(&legacy)).unwrap();
    drop(db);
    let exported=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    assert!(exported.records.iter().any(|r| r.kind=="legacy" && r.id==1),
        "同步导出必须保留旧类型记录，不能因未知类型使整包失败");
    let options=bundle::Options{records:true,medals:false,configuration:false,preferences:false};
    let loaded=bundle::capture(&dir.0,&options).unwrap();
    let path=bundle::write(&dir.0,&loaded).unwrap();
    let read=bundle::read(&path).unwrap();
    assert!(read.values["records"]["records"].as_array().unwrap().iter()
        .any(|row| row["kind"]=="legacy" && row["id"]==1));
}
#[test]
fn backup_sync_local_history_retention_suppresses_variants_claims_and_stale_replay(){
    let dir=setup();
    let mut old=Data::default();
    let first=row(7,1,"ended");
    let mut second=first.clone();second.title="另一份历史内容".into();
    let key=Key::of(&first);
    old.records=vec![first.clone(),second];
    old.claims=vec![ClaimRow{key:key.clone(),stage:1,note:"旧跟进甲".into()},ClaimRow{key:key.clone(),stage:2,note:"旧跟进乙".into()}];
    apply(&dir.0,&old).unwrap();
    assert!(count(&dir.0,"sync_variants")>=4);
    assert!(count(&dir.0,"sync_conflicts")>=2);
    let conflict=conflicts(&dir.0,0).unwrap().0.remove(0);
    resolve(&dir.0,&conflict,false).unwrap();
    let stale=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    assert!(!stale.choices.is_empty());
    assert!(count(&dir.0,"sync_choices")>0);
    let mut db=crate::database::open_existing(&dir.0).unwrap();
    assert_eq!(crate::database::maintenance(&mut db,1,0,100_000).unwrap(),1);
    drop(db);
    assert_eq!(crate::database::lookup(&crate::database::open_existing(&dir.0).unwrap(),7,42,"red",1).unwrap(),None);
    assert_eq!(count(&dir.0,"history_suppressions"),1);
    assert_eq!(count(&dir.0,"lottery_claims"),0);
    assert_eq!(count(&dir.0,"sync_variants"),0);
    assert_eq!(count(&dir.0,"sync_conflicts"),0);
    assert_eq!(count(&dir.0,"sync_choices"),0);
    let local=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    assert!(local.records.is_empty() && local.claims.is_empty() && local.choices.is_empty());
    apply(&dir.0,&stale).unwrap();
    assert_eq!(crate::database::lookup(&crate::database::open_existing(&dir.0).unwrap(),7,42,"red",1).unwrap(),None);
    assert_eq!(count(&dir.0,"lottery_claims"),0);
    assert_eq!(count(&dir.0,"sync_variants"),0);
    assert_eq!(count(&dir.0,"sync_choices"),0);
    assert_eq!(conflicts(&dir.0,0).unwrap().1,0);
    let after=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    assert!(after.records.is_empty() && after.claims.is_empty());
}

#[test]
fn backup_sync_export_rejects_raw_over_limit_even_when_suppressions_hide_rows(){
    for domain in ["record","claim"] {
        let dir=setup();let db=crate::database::open_existing(&dir.0).unwrap();
        let max=MAX_ROWS+1;
        if domain=="record" {
            db.execute_batch(&format!("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<{max})
                INSERT INTO lottery_records(uid,room,kind,lot,status,updated,ends,legacy,payload)
                SELECT '1','42','red',CAST(n AS TEXT),'ended',1,1,0,'{{}}' FROM ids;" )).unwrap();
            db.execute_batch(&format!("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<{max})
                INSERT INTO history_suppressions(uid,room,kind,lot) SELECT '1','42','red',CAST(n AS TEXT) FROM ids;
                INSERT INTO lottery_records(uid,room,kind,lot,status,updated,ends,legacy,payload) VALUES('2','42','red','1','ended',1,1,0,'{{}}');")).unwrap();
        } else {
            crate::database::claims::ensure_schema(&db).unwrap();
            db.execute_batch(&format!("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<{max})
                INSERT INTO lottery_claims(uid,room,kind,lot,stage,note)
                SELECT '1','42','red',CAST(n AS TEXT),0,'' FROM ids;" )).unwrap();
            db.execute_batch(&format!("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<{max})
                INSERT INTO history_suppressions(uid,room,kind,lot) SELECT '1','42','red',CAST(n AS TEXT) FROM ids;
                INSERT INTO lottery_claims(uid,room,kind,lot,stage,note) VALUES('2','42','red','1',0,'');")).unwrap();
        }
        assert!(export(&db).is_err(),"raw {domain} count above limit must fail rather than silently truncate hidden rows");
    }
}
#[test]
fn backup_sync_sha256_canonical_gzip_vectors_and_bounded_decode(){
    assert_eq!(bundle::hash(b"").unwrap(),"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(bundle::hash(b"abc").unwrap(),"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(bundle::canonical(&json!({"z":1,"a":{"y":2,"b":3}})).unwrap(),br#"{"a":{"b":3,"y":2},"z":1}"#);
    let compressed=bundle::compress(b"abc").unwrap();
    assert_eq!(compressed,bundle::compress(b"abc").unwrap());
    assert_eq!(bundle::expand(&compressed,3).unwrap(),b"abc");
    assert!(bundle::expand(&compressed,2).is_err());
    assert!(bundle::expand(&compressed[..compressed.len()-2],3).is_err());
}
#[test]
fn backup_sync_does_not_export_or_replace_local_hotkeys() {
    let src = setup();
    let dst = setup();
    let mut prefs = crate::ui_layout::Preferences::default();
    prefs.desktop_hotkeys = [true, false];
    prefs.sidebar_collapsed = true;
    prefs.save(&src.0).unwrap();
    let options = bundle::Options { records:false, medals:false, configuration:false, preferences:true };
    let loaded = bundle::capture(&src.0, &options).unwrap();
    assert!(loaded.values["preferences"].get("desktop_hotkeys").is_none());
    prefs.desktop_hotkeys = [false, true];
    prefs.sidebar_collapsed = false;
    prefs.save(&dst.0).unwrap();
    bundle::apply(&dst.0, &loaded).unwrap();
    let local = crate::ui_layout::Preferences::load(&dst.0).unwrap();
    assert_eq!(local.desktop_hotkeys, [false, true]);
    assert!(local.sidebar_collapsed);
}

#[test]
fn backup_sync_selected_bundle_roundtrip_excludes_credentials_and_omitted_components(){
    let dir=setup();let mut db=crate::database::open(&dir.0).unwrap();crate::database::save(&mut db,&[row(7,1,"win")]).unwrap();drop(db);
    fs::write(dir.0.join("session.dpapi"),b"private-cookie-marker").unwrap();
    fs::write(dir.0.join("webdav.dpapi"),b"private-webdav-marker").unwrap();
    fs::create_dir(dir.0.join("WebView")).unwrap();fs::write(dir.0.join("WebView").join("secret"),b"private-webview-marker").unwrap();
    let options=bundle::Options{records:true,medals:false,configuration:false,preferences:false};
    options.save(&dir.0).unwrap();assert_eq!(bundle::Options::load(&dir.0).unwrap(),options);
    let loaded=bundle::capture(&dir.0,&options).unwrap();
    assert_eq!(loaded.manifest.components.iter().map(|c|c.kind.as_str()).collect::<Vec<_>>(),["records"]);
    let path=bundle::write(&dir.0,&loaded).unwrap();let bytes=fs::read(&path).unwrap();
    for secret in [b"private-cookie-marker".as_slice(),b"private-webdav-marker",b"private-webview-marker"] {assert!(!bytes.windows(secret.len()).any(|w|w==secret));}
    let recovered=bundle::read(&path).unwrap();assert_eq!(recovered.values,loaded.values);
    let mut raw=serde_json::to_value(crate::model::Config::default()).unwrap();raw["cookie"]=json!("unknown-secret");raw["token"]=json!("unknown-token");
    fs::write(dir.0.join("config.json"),serde_json::to_vec(&raw).unwrap()).unwrap();
    let with_config=bundle::capture(&dir.0,&bundle::Options{configuration:true,..options.clone()}).unwrap();
    let config=&with_config.values["configuration"];
    assert!(config.get("cookie").is_none() && config.get("token").is_none());assert!(!serde_json::to_string(config).unwrap().contains("unknown-secret"));
    let mut unsafe_config=config.clone();
    unsafe_config["room_open_mode"]=json!("custom");
    unsafe_config["room_open_program"]=json!(r"C:\Tools\untrusted.exe");
    let safe=bundle::safe_config(&unsafe_config).unwrap();
    assert_eq!(safe.room_open_mode,"browser");
    assert!(safe.room_open_program.is_empty(),"备份导入必须清除可执行程序路径，避免后续点击时执行");
    let prefs=bundle::Options{preferences:true,..options.clone()};
    assert!(bundle::capture(&dir.0,&prefs).unwrap().values.contains_key("preferences"));
    assert!(!bundle::capture(&dir.0,&options).unwrap().values.contains_key("preferences"));
    let mut package:Json=serde_json::from_slice(&bytes).unwrap();
    package["manifest"]["components"][0]["hash"]=Json::String("0".repeat(64));fs::write(&path,serde_json::to_vec(&package).unwrap()).unwrap();
    assert!(bundle::read(&path).is_err());
    assert_eq!(count(&dir.0,"lottery_records"),1);
    let destination=setup();let old_prefs=br#"{"sidebar_collapsed":true}"#;
    fs::write(destination.0.join("ui-preferences.json"),old_prefs).unwrap();
    fs::write(destination.0.join("session.dpapi"),b"local-secret").unwrap();
    bundle::apply(&destination.0,&recovered).unwrap();
    assert_eq!(count(&destination.0,"lottery_records"),1);
    assert_eq!(fs::read(destination.0.join("ui-preferences.json")).unwrap(),old_prefs);
    assert_eq!(fs::read(destination.0.join("session.dpapi")).unwrap(),b"local-secret");
    assert_eq!(count(&destination.0,"operation_logs"),0);
    let rollback=crate::database::backup(&destination.0).unwrap();
    assert!(crate::database::backups::restore_preview(&destination.0,rollback.file_name().unwrap().to_str().unwrap()).is_ok());
}
#[test]
fn backup_sync_all_submitted_states_dominate_all_weak_states_after_reopen(){
    let dir=setup();let mut data=Data::default();let mut expected=Vec::new();let mut id=1;
    for submitted in crate::ledger::SUBMITTED_STATUSES {
        for weak in ["found","skipped","ended"] {
            let mut strong=row(1,id,submitted);strong.title.clear();strong.end=0;
            let mut hint=strong.clone();hint.status=weak.into();hint.updated=u64::MAX;
            expected.push((id,*submitted));data.records.extend([strong,hint]);id+=1;
        }
    }
    apply(&dir.0,&data).unwrap();let db=crate::database::open_existing(&dir.0).unwrap();
    for(id,status)in expected{assert_eq!(crate::database::lookup(&db,1,42,"red",id).unwrap().unwrap().status,status);}
}
#[test]
fn backup_sync_normal_claim_edit_supersedes_old_choice_after_sync_replay_and_reopen(){
    let a=setup();let b=setup();let record=claim_win(7);let key=Key::of(&record);
    let data=Data{records:vec![record.clone()],claims:vec![ClaimRow{key:key.clone(),stage:2,note:"甲".into()},ClaimRow{key,stage:3,note:"乙".into()}],..Default::default()};
    apply(&a.0,&data).unwrap();let conflict=conflicts(&a.0,0).unwrap().0.remove(0);resolve(&a.0,&conflict,false).unwrap();
    let old=export(&crate::database::read_only(&a.0).unwrap()).unwrap();
    let current=crate::database::claims::single(&a.0,&record).unwrap();
    let edited:ClaimRow=serde_json::from_str(&conflict.right).unwrap();
    let draft=crate::database::claims::Claim{stage:crate::database::claims::Stage::ALL[edited.stage as usize],note:edited.note};
    crate::database::claims::save(&a.0,&current,&draft).unwrap();
    let edit=export(&crate::database::read_only(&a.0).unwrap()).unwrap();
    for dir in [&a.0,&b.0]{for input in [&edit,&old,&data,&old]{apply(dir,input).unwrap();}
        let observed=crate::database::claims::single(dir,&record).unwrap();assert_eq!(observed.claim,draft);assert_eq!(conflicts(dir,0).unwrap().1,0);
    }
}
#[test]
fn backup_sync_claim_schema_is_shared_by_save_apply_and_resolve(){
    fn schema(dir:&Path)->String{
        crate::database::read_only(dir).unwrap().query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='lottery_claims'",[],|r|r.get(0)).unwrap()
    }
    fn check_shape(dir:&Path){
        let db=crate::database::open_existing(dir).unwrap();
        let columns:Vec<(String,i64)>=db.prepare("PRAGMA table_info(lottery_claims)").unwrap().query_map([],|r|Ok((r.get(1)?,r.get(5)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(columns,[ ("uid".into(),1), ("room".into(),2), ("kind".into(),3), ("lot".into(),4), ("stage".into(),0), ("note".into(),0) ]);
        let ddl=schema(dir);assert!(ddl.contains("CHECK(stage BETWEEN 0 AND 3)")&&ddl.contains("WITHOUT ROWID"));
        assert!(db.execute("INSERT INTO lottery_claims VALUES('1','42','red','1',4,'bad')",[]).is_err());
    }
    let record=claim_win(7);
    let local=setup();
    crate::database::save(&mut crate::database::open_existing(&local.0).unwrap(),&[record.clone()]).unwrap();
    let entry=crate::database::claims::single(&local.0,&record).unwrap();
    crate::database::claims::save(&local.0,&entry,&crate::database::claims::Claim{stage:crate::database::claims::Stage::Done,note:"本机".into()}).unwrap();
    check_shape(&local.0);let expected=schema(&local.0);

    let synced=setup();let key=Key::of(&record);
    let data=Data{records:vec![record.clone()],claims:vec![ClaimRow{key:key.clone(),stage:2,note:"同步".into()}],..Default::default()};
    apply(&synced.0,&data).unwrap();check_shape(&synced.0);assert_eq!(schema(&synced.0),expected);

    let resolved=setup();
    let conflict_data=Data{records:vec![record.clone()],claims:vec![ClaimRow{key:key.clone(),stage:2,note:"甲".into()},ClaimRow{key,stage:3,note:"乙".into()}],..Default::default()};
    apply(&resolved.0,&conflict_data).unwrap();
    let conflict=conflicts(&resolved.0,0).unwrap().0.remove(0);resolve(&resolved.0,&conflict,false).unwrap();
    check_shape(&resolved.0);assert_eq!(schema(&resolved.0),expected);
}

#[test]
fn backup_sync_local_claim_edit_uses_target_key_indexes_and_export_remains_strict(){
    let dir=setup();let target=claim_win(7);let other=row(7,2,"win");
    let mut db=crate::database::open_existing(&dir.0).unwrap();crate::database::save(&mut db,&[target.clone(),other.clone()]).unwrap();drop(db);
    let initial=crate::database::claims::single(&dir.0,&target).unwrap();
    crate::database::claims::save(&dir.0,&initial,&crate::database::claims::Claim{stage:crate::database::claims::Stage::Done,note:"target edit".into()}).unwrap();
    let db=crate::database::open_existing(&dir.0).unwrap();
    let other_key=serde_json::to_string(&Key::of(&other)).unwrap();
    db.execute("INSERT INTO sync_variants(domain,key,hash,payload) VALUES('claim',?,'bad-hash','not-json')",[other_key]).unwrap();
    let target_entry=crate::database::claims::single(&dir.0,&target).unwrap();
    crate::database::claims::save(&dir.0,&target_entry,&crate::database::claims::Claim{stage:crate::database::claims::Stage::Waiting,note:"second edit".into()}).unwrap();
    let db=crate::database::open_existing(&dir.0).unwrap();
    let key_plan:String=db.query_row("EXPLAIN QUERY PLAN SELECT hash,payload FROM sync_variants WHERE domain='claim' AND key=? ORDER BY hash",[serde_json::to_string(&Key::of(&target)).unwrap()],|r|r.get(3)).unwrap();
    let choice_plan:String=db.query_row("EXPLAIN QUERY PLAN SELECT id,chosen,event,supersedes FROM sync_choices WHERE id=? ORDER BY event",["0".repeat(64)],|r|r.get(3)).unwrap();
    assert!(key_plan.contains("PRIMARY KEY") || key_plan.contains("sync_variants_by_key"),"variant query plan: {key_plan}");
    assert!(choice_plan.contains("sync_choices_id"),"choice query plan: {choice_plan}");
    assert!(export(&db).is_err(),"全局导出仍须拒绝其他键的坏历史");
}

#[test]
fn backup_sync_key_indexes_migrate_old_schema_and_keep_large_retention_semantics() {
    // 6000 个过期键加一个新键：在磁盘临时 SQLite 上验证索引迁移、删除计划和保留语义，
    // 不把内存基准或单纯的 SQL 字符串检查当作端到端证据。
    let dir=setup();
    let mut records:Vec<_>=(1..=6000).map(|id|row(7,id,"ended")).collect();
    let mut current=row(7,6001,"ended");current.updated=100_000;current.end=100_001;records.push(current.clone());
    apply(&dir.0,&Data{records,..Default::default()}).unwrap();

    // 模拟没有新索引的既有同步表；维护入口本身必须无损补齐索引。
    let mut db=crate::database::open_existing(&dir.0).unwrap();
    db.execute_batch("DROP INDEX sync_variants_by_key; DROP INDEX sync_conflicts_by_key;").unwrap();
    crate::database::PRUNE_TABLE_QUERIES.set(0);
    assert_eq!(crate::database::maintenance(&mut db,1,0,100_000).unwrap(),6000);
    assert_eq!(crate::database::PRUNE_TABLE_QUERIES.get(),3);
    for (table,index) in [("sync_variants","sync_variants_by_key"),("sync_conflicts","sync_conflicts_by_key")] {
        let present:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?)",[index],|r|r.get(0)).unwrap();
        assert!(present,"{table} must gain {index} during the idempotent schema upgrade");
    }
    let stale_key=serde_json::to_string(&Key::of(&row(7,1,"ended"))).unwrap();
    let variant_plan:String=db.query_row("EXPLAIN QUERY PLAN DELETE FROM sync_variants WHERE key=?",[&stale_key],|r|r.get(3)).unwrap();
    let conflict_plan:String=db.query_row("EXPLAIN QUERY PLAN DELETE FROM sync_conflicts WHERE key=?",[&stale_key],|r|r.get(3)).unwrap();
    assert!(variant_plan.contains("sync_variants_by_key"),"variant delete plan: {variant_plan}");
    assert!(conflict_plan.contains("sync_conflicts_by_key"),"conflict delete plan: {conflict_plan}");
    assert_eq!(crate::database::lookup(&db,7,42,"red",6001).unwrap().map(|r|r.id),Some(6001));
    assert_eq!(db.query_row("SELECT count(*) FROM sync_variants",[],|r|r.get::<_,usize>(0)).unwrap(),1);
    assert_eq!(db.query_row("SELECT count(*) FROM sync_conflicts",[],|r|r.get::<_,usize>(0)).unwrap(),0);
}

#[test]
fn backup_sync_claim_note_boundaries_match_local_claim_validation() {
    let record=row(7,1,"win");
    let key=Key::of(&record);
    for note in ["a".repeat(199), "a".repeat(200), "🧪".repeat(200)] {
        let data=Data{records:vec![record.clone()],claims:vec![ClaimRow{key:key.clone(),stage:2,note}],..Default::default()};
        assert!(data.validate().is_ok());
    }
    for note in ["a".repeat(201),"a\0b".into(),"a\u{001f}b".into(),"a\u{2028}b".into(),"a\u{2029}b".into()] {
        let data=Data{records:vec![record.clone()],claims:vec![ClaimRow{key:key.clone(),stage:2,note}],..Default::default()};
        let error=data.validate().unwrap_err();
        assert_eq!(format!("{error:#}"),"同步跟进阶段或备注无效");
    }
}

#[test]
fn backup_sync_export_recovers_legacy_choice_without_conflict_mapping(){
    let source=setup();let record=row(7,1,"win");let key=Key::of(&record);
    let left=ClaimRow{key:key.clone(),stage:2,note:"旧决定左值".into()};
    let right=ClaimRow{key:key.clone(),stage:3,note:"旧决定右值".into()};
    let left_hash=hash(&canonical(&left).unwrap()).unwrap();
    let right_hash=hash(&canonical(&right).unwrap()).unwrap();
    let (a,b)=if left_hash<right_hash{(&left_hash,&right_hash)}else{(&right_hash,&left_hash)};
    let id=conflict_id("claim",&key,a,b).unwrap();
    let choice=Choice::decision(id.clone(),right_hash.clone(),&[]).unwrap();

    let mut db=crate::database::open_existing(&source.0).unwrap();
    crate::database::save(&mut db,&[record.clone()]).unwrap();
    crate::database::claims::ensure_schema(&db).unwrap();
    db.execute("INSERT INTO lottery_claims VALUES(?,?,?,?,?,?)",params![
        key.uid.to_string(),key.room.to_string(),key.kind,key.lot.to_string(),right.stage,right.note
    ]).unwrap();
    db.execute_batch(SYNC_SCHEMA).unwrap();
    for (value,stored_hash) in [(&left,left_hash),(&right,right_hash)] {
        let payload=canonical(value).unwrap();
        db.execute("INSERT INTO sync_variants(domain,key,hash,payload) VALUES('claim',?,?,?)",params![
            serde_json::to_string(&key).unwrap(),stored_hash,std::str::from_utf8(&payload).unwrap()
        ]).unwrap();
    }
    // This is the legacy shape: record_claim_edit wrote the decision but not
    // the corresponding sync_conflicts row.
    db.execute("INSERT INTO sync_choices VALUES(?,?,?,?)",params![
        choice.id,choice.chosen,choice.event,serde_json::to_string(&choice.supersedes).unwrap()
    ]).unwrap();
    drop(db);

    let exported=export(&crate::database::read_only(&source.0).unwrap()).unwrap();
    assert_eq!(exported.choices,vec![choice]);
    assert_eq!(count(&source.0,"sync_conflicts"),0);

    let destination=setup();
    apply(&destination.0,&exported).unwrap();
    assert_eq!(count(&destination.0,"sync_conflicts"),1,"应用导出应补回冲突映射");
    assert_eq!(conflicts(&destination.0,0).unwrap().1,0,"恢复的旧决定应继续生效");
    assert_eq!(export(&crate::database::read_only(&destination.0).unwrap()).unwrap().choices,exported.choices);
}

#[test]
fn backup_sync_maintenance_keeps_recoverable_legacy_choice(){
    let dir=setup();let record=row(7,1,"win");let key=Key::of(&record);
    let left=ClaimRow{key:key.clone(),stage:2,note:"维护左值".into()};
    let right=ClaimRow{key:key.clone(),stage:3,note:"维护右值".into()};
    let left_hash=hash(&canonical(&left).unwrap()).unwrap();
    let right_hash=hash(&canonical(&right).unwrap()).unwrap();
    let (a,b)=if left_hash<right_hash{(&left_hash,&right_hash)}else{(&right_hash,&left_hash)};
    let id=conflict_id("claim",&key,a,b).unwrap();
    let choice=Choice::decision(id,right_hash.clone(),&[]).unwrap();
    let mut db=crate::database::open_existing(&dir.0).unwrap();
    crate::database::save(&mut db,&[record]).unwrap();db.execute_batch(SYNC_SCHEMA).unwrap();
    for (value,stored_hash) in [(&left,left_hash),(&right,right_hash)] {
        let payload=canonical(value).unwrap();
        db.execute("INSERT INTO sync_variants(domain,key,hash,payload) VALUES('claim',?,?,?)",params![
            serde_json::to_string(&key).unwrap(),stored_hash,std::str::from_utf8(&payload).unwrap()
        ]).unwrap();
    }
    db.execute("INSERT INTO sync_choices VALUES(?,?,?,?)",params![
        choice.id,choice.chosen,choice.event,serde_json::to_string(&choice.supersedes).unwrap()
    ]).unwrap();drop(db);
    let mut db=crate::database::open_existing(&dir.0).unwrap();
    assert_eq!(crate::database::maintenance(&mut db,1,0,100_000).unwrap(),0);
    drop(db);
    assert_eq!(count(&dir.0,"sync_variants"),2);
    assert_eq!(count(&dir.0,"sync_choices"),1);
}

#[test]
fn backup_sync_export_rejects_tampered_variant_key_and_hash_atomically(){
    for tamper in ["key","hash"] {
        let dir=setup();let existing=row(7,1,"win");
        let mut db=crate::database::open_existing(&dir.0).unwrap();
        crate::database::save(&mut db,&[existing.clone()]).unwrap();db.execute_batch(SYNC_SCHEMA).unwrap();
        let payload=canonical(&existing).unwrap();let correct_hash=hash(&payload).unwrap();
        let stored_key=if tamper=="key" {serde_json::to_string(&Key::of(&row(8,1,"win"))).unwrap()}else{serde_json::to_string(&Key::of(&existing)).unwrap()};
        let stored_hash=if tamper=="hash" {if correct_hash=="0".repeat(64){"1".repeat(64)}else{"0".repeat(64)}}else{correct_hash};
        db.execute("INSERT INTO sync_variants(domain,key,hash,payload) VALUES('record',?,?,?)",params![stored_key,stored_hash,std::str::from_utf8(&payload).unwrap()]).unwrap();drop(db);

        assert!(export(&crate::database::read_only(&dir.0).unwrap()).is_err(),"{tamper} mismatch must reject a valid JSON payload");
        let incoming=Data{records:vec![row(7,1,"lose")],..Default::default()};
        assert!(apply_components(&dir.0,Some(&incoming),None).is_err(),"{tamper} mismatch must abort sync application");
        let db=crate::database::open_existing(&dir.0).unwrap();
        assert_eq!(crate::database::lookup(&db,7,42,"red",1).unwrap().unwrap(),existing,"failed import must roll back row projection");
        assert_eq!(count(&dir.0,"sync_variants"),1,"failed import must preserve corrupt history unchanged");
    }
}

#[test]
fn backup_sync_local_claim_edit_limits_fail_atomically(){
    let record=claim_win(7);let key=Key::of(&record);
    let dir=setup();let mut db=crate::database::open_existing(&dir.0).unwrap();crate::database::save(&mut db,&[record.clone()]).unwrap();
    super::super::claims::ensure_schema(&db).unwrap();
    db.execute("INSERT INTO lottery_claims VALUES('7','42','anchor','1',0,'')",[]).unwrap();
    let original=crate::database::claims::single(&dir.0,&record).unwrap();
    db.execute_batch(SYNC_SCHEMA).unwrap();
    for n in 0..256 {
        let value=ClaimRow{key:key.clone(),stage:2,note:format!("stored-{n}")};let bytes=canonical(&value).unwrap();
        db.execute("INSERT INTO sync_variants VALUES('claim',?,?,?)",params![serde_json::to_string(&key).unwrap(),hash(&bytes).unwrap(),std::str::from_utf8(&bytes).unwrap()]).unwrap();
    }
    drop(db);
    let too_many=crate::database::claims::Claim{stage:crate::database::claims::Stage::Done,note:"257th".into()};
    assert!(crate::database::claims::save(&dir.0,&original,&too_many).is_err());
    assert_eq!(crate::database::claims::single(&dir.0,&record).unwrap().claim,original.claim);
    assert_eq!(count(&dir.0,"sync_variants"),256);

    let dir=setup();let mut db=crate::database::open_existing(&dir.0).unwrap();crate::database::save(&mut db,&[record.clone()]).unwrap();
    super::super::claims::ensure_schema(&db).unwrap();db.execute("INSERT INTO lottery_claims VALUES('7','42','anchor','1',0,'')",[]).unwrap();
    let original=crate::database::claims::single(&dir.0,&record).unwrap();db.execute_batch(SYNC_SCHEMA).unwrap();
    let old=ClaimRow{key:key.clone(),stage:2,note:"old".into()};let old_bytes=canonical(&old).unwrap();let old_hash=hash(&old_bytes).unwrap();
    db.execute("INSERT INTO sync_variants VALUES('claim',?,?,?)",params![serde_json::to_string(&key).unwrap(),old_hash,std::str::from_utf8(&old_bytes).unwrap()]).unwrap();
    let too_deep=crate::database::claims::Claim{stage:crate::database::claims::Stage::Done,note:"new".into()};
    let new_row=ClaimRow{key:key.clone(),stage:too_deep.stage as i64,note:too_deep.note.clone()};let new_hash=hash(&canonical(&new_row).unwrap()).unwrap();
    let (a,b)=if old_hash<new_hash{(&old_hash,&new_hash)}else{(&new_hash,&old_hash)};let id=conflict_id("claim",&key,a,b).unwrap();
    let supersedes:Vec<String>=(0..4096).map(|n|format!("{n:064x}")).collect();
    let event=hash(&canonical(&(&id,&old_hash,&supersedes)).unwrap()).unwrap();
    assert!(!supersedes.contains(&event));
    db.execute("INSERT INTO sync_choices VALUES(?,?,?,?)",params![id,old_hash,event,serde_json::to_string(&supersedes).unwrap()]).unwrap();drop(db);
    assert!(crate::database::claims::save(&dir.0,&original,&too_deep).is_err());
    assert_eq!(crate::database::claims::single(&dir.0,&record).unwrap().claim,original.claim);
    assert_eq!(count(&dir.0,"sync_variants"),1);assert_eq!(count(&dir.0,"sync_choices"),1);
}
#[test]
fn backup_sync_sixty_four_versions_can_resolve_and_recover_after_sixty_fifth_rejected(){
    let dir=setup();let record=row(7,1,"win");
    let variants:Vec<_>=(0..65).map(|n|ClaimRow{key:Key::of(&record),stage:2,note:format!("历史版本{n}")}).collect();
    let data=Data{records:vec![record],claims:variants[..64].to_vec(),..Default::default()};
    apply(&dir.0,&data).unwrap();let before=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    let extra=Data{records:data.records.clone(),claims:vec![variants[64].clone()],..Default::default()};
    assert!(apply(&dir.0,&extra).is_err());let after=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    assert_eq!(canonical(&before).unwrap(),canonical(&after).unwrap(),"第65次失败不能留下半批版本");
    let conflict=conflicts(&dir.0,0).unwrap().0.remove(0);resolve(&dir.0,&conflict,false).unwrap();
    apply(&dir.0,&extra).unwrap();
    let recovered=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();assert_eq!(recovered.claims.len(),65);
    apply(&dir.0,&recovered).unwrap();assert_eq!(export(&crate::database::open_existing(&dir.0).unwrap()).unwrap().claims.len(),65);
}
#[test]
fn backup_sync_two_hundred_fifty_six_historical_versions_and_limit_failure_are_atomic(){
    let dir=setup();let record=row(7,1,"win");let key=Key::of(&record);
    let variants:Vec<_>=(0..257).map(|n|ClaimRow{key:key.clone(),stage:2,note:format!("归档{n}")}).collect();
    let winner=hash(&canonical(&variants[0]).unwrap()).unwrap();let mut choices=Vec::new();
    for old in &variants[1..256]{let old=hash(&canonical(old).unwrap()).unwrap();let(a,b)=if old<winner{(&old,&winner)}else{(&winner,&old)};let id=conflict_id("claim",&key,a,b).unwrap();choices.push(Choice::decision(id,winner.clone(),&[]).unwrap());}
    let data=Data{records:vec![record],claims:variants[..256].to_vec(),choices};apply(&dir.0,&data).unwrap();
    let before=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();assert_eq!(before.claims.len(),256);
    let extra=Data{records:data.records.clone(),claims:vec![variants[256].clone()],..Default::default()};
    let error=apply(&dir.0,&extra).unwrap_err();assert!(format!("{error:#}").contains("256"));
    let after=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();assert_eq!(canonical(&before).unwrap(),canonical(&after).unwrap());
}
#[test]
fn backup_sync_causal_decisions_replace_two_and_three_device_choices_without_clock(){
    let a=setup();let b=setup();let c=setup();
    let data=Data{records:vec![row(7,1,"win")],claims:vec![ClaimRow{key:Key::of(&row(7,1,"win")),stage:2,note:"甲".into()},ClaimRow{key:Key::of(&row(7,1,"win")),stage:3,note:"乙".into()}],..Default::default()};
    for dir in [&a.0,&b.0,&c.0]{apply(dir,&data).unwrap();}
    let conflict=conflicts(&a.0,0).unwrap().0.remove(0);
    resolve(&a.0,&conflict,false).unwrap();resolve(&b.0,&conflict,true).unwrap();resolve(&c.0,&conflict,false).unwrap();
    let read=|p:&Path|{let db=crate::database::read_only(p).unwrap();export(&db).unwrap()};
    let old_a=read(&a.0);let old_b=read(&b.0);let old_c=read(&c.0);
    apply(&a.0,&old_b).unwrap();assert_eq!(conflicts(&a.0,0).unwrap().1,1);
    resolve(&a.0,&conflict,true).unwrap();let decision=read(&a.0);
    for dir in [&a.0,&b.0,&c.0]{for old in [&decision,&old_a,&old_b,&old_c,&old_a]{apply(dir,old).unwrap();}assert_eq!(conflicts(dir,0).unwrap().1,0);}
}
#[test]
fn backup_sync_stale_opposite_resolution_is_rejected_without_changing_values_or_choices(){
    let dir=setup();let record=claim_win(7);
    let data=Data{records:vec![record.clone()],claims:vec![ClaimRow{key:Key::of(&record),stage:2,note:"甲".into()},ClaimRow{key:Key::of(&record),stage:3,note:"乙".into()}],..Default::default()};
    apply(&dir.0,&data).unwrap();let stale=conflicts(&dir.0,0).unwrap().0.remove(0);
    resolve(&dir.0,&stale,false).unwrap();assert_eq!(conflicts(&dir.0,0).unwrap().1,0);
    let before=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    let claim=crate::database::claims::single(&dir.0,&record).unwrap().claim;
    let chosen:ClaimRow=serde_json::from_str(&stale.left).unwrap();
    assert_eq!(claim.stage as i64,chosen.stage);assert_eq!(claim.note,chosen.note);
    assert!(!before.choices.is_empty());
    let error=resolve(&dir.0,&stale,true).unwrap_err();assert!(format!("{error:#}").contains("冲突已变化"));
    let after=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    assert_eq!(canonical(&before).unwrap(),canonical(&after).unwrap(),"旧界面的相反选择不能改变主值或因果选择历史");
    assert_eq!(crate::database::claims::single(&dir.0,&record).unwrap().claim,claim);
    assert_eq!(conflicts(&dir.0,0).unwrap().1,0);
}
#[test]
fn backup_sync_nonrecord_components_do_not_reapply_old_claim_choices(){
    let dir=setup();let record=claim_win(7);
    let data=Data{records:vec![record.clone()],claims:vec![ClaimRow{key:Key::of(&record),stage:2,note:"甲".into()},ClaimRow{key:Key::of(&record),stage:3,note:"乙".into()}],..Default::default()};
    apply(&dir.0,&data).unwrap();let conflict=conflicts(&dir.0,0).unwrap().0.remove(0);resolve(&dir.0,&conflict,false).unwrap();
    let initial=crate::database::claims::single(&dir.0,&record).unwrap();let current=crate::database::claims::Claim{stage:crate::database::claims::Stage::Waiting,note:"后来正常编辑".into()};
    crate::database::claims::save(&dir.0,&initial,&current).unwrap();
    let before=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();
    for kind in ["preferences","configuration","medals"]{
        let opts=bundle::Options{records:false,medals:kind=="medals",configuration:kind=="configuration",preferences:kind=="preferences"};
        let loaded=bundle::capture(&dir.0,&opts).unwrap();bundle::apply(&dir.0,&loaded).unwrap();
        assert_eq!(crate::database::claims::single(&dir.0,&record).unwrap().claim,current);
        let after=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();assert_eq!(bundle::canonical(&after).unwrap(),bundle::canonical(&before).unwrap());
    }
}
#[test]
fn backup_sync_medal_whitelist_strips_device_execution_authorizations(){
    use base64::Engine as _;
    let dir=setup();let medal=crate::medal::Medal{anchor:9,name:"主播".into(),..Default::default()};
    let raw=json!({"uid":7,"medals":[medal],"selected":[9],"selection_saved":true,"last_message":"之前任务","sync_details":true,"auto_like":true,"refreshed_at":1,"cookie":"secret"});
    let db=crate::database::open_existing(&dir.0).unwrap();db.execute("INSERT INTO medal_cache VALUES('7',?)",[serde_json::to_vec(&raw).unwrap()]).unwrap();drop(db);
    let loaded=bundle::capture(&dir.0,&bundle::Options{records:false,medals:true,configuration:false,preferences:false}).unwrap();
    let encoded=loaded.values["medals"]["caches"][0]["payload"].as_str().unwrap();
    let cache:Json=serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(encoded).unwrap()).unwrap();
    assert_eq!(cache["auto_like"],false);assert_eq!(cache["selected"],json!([]));assert_eq!(cache["selection_saved"],true);assert!(cache.get("cookie").is_none());
    let destination=setup();bundle::apply(&destination.0,&loaded).unwrap();let stored=crate::database::medal(&destination.0,7).unwrap().unwrap();
    let restored:Json=serde_json::from_slice(&stored).unwrap();assert_eq!(restored["auto_like"],false);assert_eq!(restored["selected"],json!([]));
    let mut bad=loaded.values["medals"].clone();bad["caches"][0]["uid"]=json!("8");assert!(validate_medals(&bad).is_err());
}
#[test]
fn backup_sync_fifty_thousand_distinct_rows_survive_second_export_and_apply(){
    let dir=setup();let data=Data{records:(0..50_001).map(|id|row(7,id,"found")).collect(),..Default::default()};
    apply_components(&dir.0,Some(&data),None).unwrap();
    let first=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();assert_eq!(first.records.len(),50_001);
    let second=apply_components(&dir.0,Some(&first),None).unwrap();assert_eq!((second.inserted,second.changed),(0,0));
    let after=export(&crate::database::read_only(&dir.0).unwrap()).unwrap();assert_eq!(after.records.len(),50_001);
}
#[test]
fn backup_sync_idempotent_full_keys_conflicts_choices_and_no_executable_tasks(){
    let dir=setup();let mut local=Data{records:vec![row(7,1,"win"),row(8,1,"joined")],..Default::default()};
    local.claims.push(ClaimRow{key:Key::of(&local.records[0]),stage:2,note:"备注甲".into()});
    let first=apply(&dir.0,&local).unwrap();assert_eq!(first.inserted,2);
    let mut remote=Data{records:vec![row(7,1,"found"),row(8,2,"uncertain")],..Default::default()};
    remote.claims.push(ClaimRow{key:Key::of(&remote.records[0]),stage:3,note:"备注乙".into()});
    let summary=apply(&dir.0,&remote).unwrap();assert_eq!(summary.inserted,1);assert_eq!(summary.conflicts,2);
    assert_eq!(crate::database::lookup(&super::super::read_only(&dir.0).unwrap(),7,42,"red",1).unwrap().unwrap().status,"win");
    assert_eq!(count(&dir.0,"lottery_records"),3);assert_eq!(count(&dir.0,"operation_logs"),0);assert_eq!(count(&dir.0,"lottery_follows"),0);
    let again=apply(&dir.0,&remote).unwrap();assert_eq!((again.inserted,again.changed,again.conflicts),(0,0,2));
    let (choices,total)=conflicts(&dir.0,0).unwrap();assert_eq!(total,2);
    let claim=choices.iter().find(|c|c.domain=="claim").unwrap();resolve(&dir.0,claim,false).unwrap();
    assert_eq!(conflicts(&dir.0,0).unwrap().1,1);
    apply(&dir.0,&remote).unwrap();assert_eq!(conflicts(&dir.0,0).unwrap().1,1,"重放不得复活已解决冲突");
    assert_eq!(count(&dir.0,"operation_logs"),0);
}
#[test]
fn backup_sync_immediate_recheck_and_partial_failure_roll_back_projection_and_rows(){
    let dir=setup();let input=Data{records:vec![claim_win(1),row(1,2,"joined")],..Default::default()};
    let mut db=crate::database::open_existing(&dir.0).unwrap();
    {let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();assert!(apply_tx(&tx,&input,None,Some(1)).is_err());}
    assert_eq!(count(&dir.0,"lottery_records"),0);assert_eq!(count(&dir.0,"lottery_search"),0);assert_eq!(count(&dir.0,"operation_logs"),0);
    apply(&dir.0,&input).unwrap();
    let mut remote=input.clone();remote.claims.push(ClaimRow{key:Key::of(&input.records[0]),stage:1,note:"远端计划".into()});
    let db=crate::database::read_only(&dir.0).unwrap();let _planned=export(&db).unwrap();drop(db);
    let current=crate::database::claims::single(&dir.0,&input.records[0]).unwrap();
    crate::database::claims::save(&dir.0,&current,&crate::database::claims::Claim{stage:crate::database::claims::Stage::Done,note:"本机计划后修改".into()}).unwrap();
    apply(&dir.0,&remote).unwrap();assert!(conflicts(&dir.0,0).unwrap().1>0);
    let db=crate::database::read_only(&dir.0).unwrap();
    let search:usize=db.query_row("SELECT count(*) FROM lottery_search WHERE title LIKE '%同步奖品%'",[],|r|r.get(0)).unwrap();assert_eq!(search,2);
}
#[test]
fn backup_sync_cross_file_second_commit_failure_and_startup_recovery_restore_every_component(){
    let dir=setup();let source=setup();
    let old_config=serde_json::to_vec(&crate::model::Config::default()).unwrap();
    fs::write(dir.0.join("config.json"),&old_config).unwrap();
    let old_prefs=br#"{"sidebar_collapsed":false}"#;fs::write(dir.0.join("ui-preferences.json"),old_prefs).unwrap();
    let mut changed=crate::model::Config::default();changed.auto_start_monitor=true;changed.auto_red=true;
    fs::write(source.0.join("config.json"),serde_json::to_vec(&changed).unwrap()).unwrap();
    fs::write(source.0.join("ui-preferences.json"),br#"{"sidebar_collapsed":true}"#).unwrap();
    let mut db=crate::database::open_existing(&source.0).unwrap();crate::database::save(&mut db,&[row(7,3,"win")]).unwrap();drop(db);
    let loaded=bundle::capture(&source.0,&bundle::Options{records:true,medals:false,configuration:true,preferences:true}).unwrap();
    bundle::FAIL_FILE_COMMIT.store(2,Ordering::Relaxed);
    let result=bundle::apply(&dir.0,&loaded);bundle::FAIL_FILE_COMMIT.store(0,Ordering::Relaxed);
    let error=result.expect_err("第二次普通配置提交应触发注入失败");
    assert_eq!(count(&dir.0,"lottery_records"),0,"整包失败后数据库必须回滚：{error:#}");
    assert_eq!(fs::read(dir.0.join("config.json")).unwrap(),old_config);assert_eq!(fs::read(dir.0.join("ui-preferences.json")).unwrap(),old_prefs);
    let rollback=crate::database::backup(&dir.0).unwrap();
    use base64::Engine as _;
    let journal=json!({"version":1,"rollback":rollback.file_name().unwrap().to_str().unwrap(),"originals":{"config.json":base64::engine::general_purpose::STANDARD.encode(&old_config),"ui-preferences.json":base64::engine::general_purpose::STANDARD.encode(old_prefs)}});
    fs::write(dir.0.join("bundle-recovery.json"),serde_json::to_vec(&journal).unwrap()).unwrap();
    apply(&dir.0,&Data{records:vec![row(7,99,"win")],..Default::default()}).unwrap();
    fs::write(dir.0.join("config.json"),serde_json::to_vec(&changed).unwrap()).unwrap();
    assert_eq!(count(&dir.0,"lottery_records"),1,"模拟DB提交+config写入后进程中断、prefs尚未写的真实中间状态");
    assert!(bundle::recover_pending(&dir.0).unwrap());assert_eq!(count(&dir.0,"lottery_records"),0);
    assert_eq!(fs::read(dir.0.join("config.json")).unwrap(),old_config);assert_eq!(fs::read(dir.0.join("ui-preferences.json")).unwrap(),old_prefs);
    bundle::apply(&dir.0,&loaded).unwrap();
    let config:crate::model::Config=serde_json::from_slice(&fs::read(dir.0.join("config.json")).unwrap()).unwrap();
    assert!(!config.auto_start_monitor && !config.auto_red && !config.start_with_windows);
}
