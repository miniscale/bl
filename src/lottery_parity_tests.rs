// 这组回归测试由引擎测试模块引入，复用回环服务模拟接口变化。除了检查账本，还核对请求次数、日志和提醒。
use super::*;

// 每例单独创建账本目录，重开同一目录模拟进程恢复；析构时清理，避免用例间共享防重或关注状态。
struct TestLedgerDir(std::path::PathBuf);
impl TestLedgerDir {
    fn new(name:&str)->Self {
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path=std::env::temp_dir().join(format!("bili-{name}-{}-{stamp}",std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestLedgerDir {
    fn drop(&mut self) {std::fs::remove_dir_all(&self.0).unwrap();}
}

#[tokio::test]
async fn stream_history_monitor_commits_multiple_changes_without_medal_wall() -> Result<()> {
    let dir = TestLedgerDir::new("stream-monitor");
    let mut ledger = Ledger::open(&dir.0)?;
    let cfg = runtime_config(Config { rooms: vec![8], result_check_enabled: false, ..Default::default() });
    let stop = Arc::new(AtomicBool::new(false));
    let api = Api::new(String::new(), stop.clone())?;
    let view = Arc::new(Mutex::new(crate::model::View::default()));
    let (work, rx) = mpsc::channel(1);
    let (results, rr) = mpsc::channel(1);
    let (_manual, mr) = mpsc::channel(1);
    let start = std::time::Instant::now();
    for (i, status) in [0, 1, 1, 2, 0, 1].into_iter().enumerate() {
        api.record_room(8, 9, status, start + Duration::from_millis(i as u64));
    }
    // 在消费线程真正写入后关闭两个队列；不依赖任何账号、网络或界面合并勋章墙。
    let worker = process_work(&cfg, &api, 1, &mut ledger, &stop, &stop, &view, rx, rr, mr);
    let check = async {
        loop {
            let page = crate::database::stream_history(&dir.0, 8, Some(9), 0, 10)?;
            if page.total > 0 {
                assert_eq!(page.rows.iter().map(|event| event.live).collect::<Vec<_>>(), [true, false, true]);
                drop((work, results));
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(worker, check) }).await??;
    Ok(())
}

// 结果队列优先于发现队列：本人中奖先建账，重复结果不能多发提醒，他人中奖不能凭空创建参与记录。
#[tokio::test]
async fn queued_winner_survives_discovery_and_duplicate_replay() -> Result<()> {
    let dir=TestLedgerDir::new("early-win");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],result_check_enabled:false,..Default::default()});
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new(String::new(),stop.clone())?;
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let (work,rx)=mpsc::channel(3);
    let (results,rr)=mpsc::channel(3);
    let (_manual,mr)=mpsc::channel(1);
    work.try_send(Work::Hint{room:configured_room(&cfg,2),kind:"anchor",value:json!({"id":3})}).unwrap();
    for (id,uid) in [(3,1),(3,1),(4,9)] {
        results.try_send(Work::Result{room:2,kind:"anchor".into(),value:json!({"id":id,"award_users":[{"uid":uid}]})}).unwrap();
    }
    drop((work,results));
    tokio::time::timeout(Duration::from_secs(3),process_work(&cfg,&api,1,&mut ledger,&stop,&stop,&view,rx,rr,mr)).await??;
    let saved=Ledger::open(&dir.0)?;
    assert_eq!(saved.rows.len(),1);
    assert_eq!(saved.find(1,2,"anchor",3).unwrap().status,"win");
    assert_eq!(view.lock().unwrap().notifications.len(),1);
    Ok(())
}

// 收尾同时失败时保留两个原因；另用相同元资料对照连接与直播状态变化，避免重连触发冗余房间保存。
#[test]
fn shutdown_keeps_both_errors_and_room_saves_ignore_reconnects() {
    let err=finish_monitor(Err(anyhow::anyhow!("监控断开")),Err(anyhow::anyhow!("磁盘已满").context("待补查 3 条"))).unwrap_err();
    let msg=format!("{err:#}");
    for part in ["监控断开","磁盘已满","待补查 3 条"] {assert!(msg.contains(part));}
    let mut room=RoomSnapshot{source:1,id:2,live:Some(1),..Default::default()};
    let saved=HashMap::from([(1,room.clone())]);
    room.connected=true;room.live=Some(0);
    assert!(changed_rooms(&[room.clone()],&saved).is_empty());
    room.title="新标题".into();
    assert_eq!(changed_rooms(&[room.clone()],&saved),[room]);
}

// 同房换主播再换回会更新来源代次。旧发现和写入必须失效，独立的本人中奖证据仍按原账本键采纳。
#[tokio::test]
async fn anchor_change_invalidates_queued_lottery_but_keeps_winner_evidence() -> Result<()> {
    let dir=TestLedgerDir::new("anchor-change");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2,20],auto_anchor:true,auto_follow:true,..Default::default()});
    let mut room=configured_room(&cfg,2);
    let mut alias=configured_room(&cfg,20);
    let check=|room:&mut Room,anchor| {
        let info=RoomInfo{id:2,anchor,live:1,name:String::new(),title:None,live_time:None};
        assert!(publish_room_identity(&cfg,room,&info));
        apply_room_info(room,info,&cfg.lock().unwrap(),now());
    };
    check(&mut room,7);check(&mut alias,7);
    let old=room.clone();
    let value=json!({"id":3,"end_time":now()+300,"join_type":0,"require_type":1,"award_name":"鲜花"});
    let (work,rx)=mpsc::channel(1);
    queue_lotteries(&room,"anchor",vec![value.clone()],&work,&cfg).await?;
    check(&mut room,7);
    assert!(room_current(&cfg.lock().unwrap(),&old));
    check(&mut room,8);
    assert!(!room_current(&cfg.lock().unwrap(),&alias));
    assert!(write_guard(&cfg,&old,"anchor","鲜花",now()+300,true,&value).is_err());
    check(&mut room,7);
    assert!(!room_current(&cfg.lock().unwrap(),&old));
    let stop=Arc::new(AtomicBool::new(false));
    let server=local_server(|_,_|json!({"mid":0,"attribute":0}));
    let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let (results,rr)=mpsc::channel(1);
    let (_manual,mr)=mpsc::channel(1);
    results.try_send(Work::Result{room:2,kind:"anchor".into(),value:json!({"id":4,"award_users":[{"uid":1}]})}).unwrap();
    drop((work,results));
    process_work(&cfg,&api,1,&mut ledger,&stop,&stop,&view,rx,rr,mr).await?;
    assert!(server.requests.lock().unwrap().is_empty());
    let saved=Ledger::open(&dir.0)?;
    assert!(saved.find(1,2,"anchor",3).is_none());
    assert_eq!(saved.find(1,2,"anchor",4).unwrap().status,"win");
    Ok(())
}

// 新增关注后复核发现服务端已参与且延后开奖，不能再发参与请求，取关期限必须延到新的开奖秒。
#[tokio::test]
async fn rechecked_join_retains_follow_until_delayed_draw() -> Result<()> {
    let dir=TestLedgerDir::new("recheck-delay");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],auto_anchor:true,auto_follow:true,auto_unfollow:true,..Default::default()});
    let mut room=configured_room(&cfg,2);room.anchor=7;
    let stop=Arc::new(AtomicBool::new(false));
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let end=now()+300;
    let server=local_server(move |req,_| {
        if req.contains("/x/relation?") {return json!({"attribute":0});}
        if req.contains("Anchor/Check") {return json!({"id":3,"end_time":end+90,"require_type":1,"status":2});}
        assert!(req.starts_with("POST /x/relation/modify "));
        json!({})
    });
    let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    let value=json!({"id":3,"end_time":end,"join_type":0,"require_type":1,"award_name":"鲜花"});
    handle_lottery(&api,&cfg,1,&room,"anchor",value,&mut ledger,&view,&stop).await?;
    let saved=Ledger::open(&dir.0)?;
    assert_eq!(saved.find(1,2,"anchor",3).unwrap().status,"joined");
    assert!(saved.follow_reviews(1)?.is_empty());
    assert!(saved.due_follow(1,end+89)?.is_none());
    assert_eq!(saved.due_follow(1,end+90)?.unwrap().0,7);
    assert_eq!(server.requests.lock().unwrap().len(),3);
    Ok(())
}

// join_type=2 是接口明确给出的“预约当前挂载游戏”，不是未知数据，也不是关注就能参与。
// 本程序不代为预约：不查关注关系、不发关注或参与请求，只保留真实条件和方式供详情核对。
#[tokio::test]
async fn anchor_game_reservation_is_skipped_as_known_method_without_any_request() -> Result<()> {
    let dir=TestLedgerDir::new("anchor-reserve");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],auto_anchor:true,auto_follow:true,..Default::default()});
    let mut room=configured_room(&cfg,2);room.anchor=7;
    let stop=Arc::new(AtomicBool::new(false));
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let server=local_server(|_,_|json!({}));
    let api=Api::new(String::new(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    let end=now()+300;
    let value=json!({"id":16674128,"end_time":end,"status":1,"join_type":2,"require_type":1,"require_value":0,
        "require_text":"关注主播","join_type_text":"用户在本直播间预约当前挂载游戏",
        "award_name":"bilibili限定周边（随机","award_num":1,"gift_id":0,"gift_price":0,"gift_num":0,"cur_gift_num":0});
    handle_lottery(&api,&cfg,1,&room,"anchor",value,&mut ledger,&view,&stop).await?;
    let saved=Ledger::open(&dir.0)?;
    let row=saved.find(1,2,"anchor",16674128).unwrap();
    assert_eq!(row.status,"skipped");
    assert_eq!(row.detail,"需预约当前挂载的游戏，暂不支持自动参与，已跳过");
    assert_eq!(row.info.requirement,"关注主播");
    assert_eq!(row.info.method,"用户在本直播间预约当前挂载游戏");
    assert!(server.requests.lock().unwrap().is_empty());
    assert!(view.lock().unwrap().logs.iter().any(|line|line.contains("需预约当前挂载的游戏")));
    Ok(())
}

// 用触发器让延期落盘失败，验证旧取关任务在重开账本后仍被暂停，其他目标可处理，恢复后取较晚的延期意图。
#[tokio::test]
async fn failed_extension_blocks_only_its_old_task_across_restart() -> Result<()> {
    let dir=TestLedgerDir::new("failed-extension");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],auto_unfollow:true,..Default::default()});
    let mut room=configured_room(&cfg,2);room.anchor=7;
    let stop=Arc::new(AtomicBool::new(false));
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let end=now()+300;
    let server=local_server(|_,_|json!({}));
    let api=Api::new(String::new(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    ledger.entry(1,2,"anchor",3)?.track_follow(7,end,Some(now()))?;
    let db=crate::database::open(&dir.0)?;
    db.execute_batch("CREATE TRIGGER reject_extension BEFORE UPDATE OF ends ON lottery_follows
        BEGIN SELECT RAISE(ABORT,'extension unavailable'); END;")?;
    let value=json!({"id":4,"status":2,"end_time":end+90,"require_type":1});
    handle_lottery(&api,&cfg,1,&room,"anchor",value,&mut ledger,&view,&stop).await?;
    assert!(ledger.due_follow(1,end)?.is_none());
    drop(ledger);
    let mut saved=Ledger::open(&dir.0)?;
    assert_eq!(saved.find(1,2,"anchor",4).unwrap().status,"joined");
    assert!(saved.due_follow(1,end+90)?.is_none());
    auto_unfollow::process_one(&api,&cfg,1,&saved,&view,end).await?;
    assert!(server.requests.lock().unwrap().is_empty());
    assert!(view.lock().unwrap().logs.iter().any(|s|s.contains("自动取关已暂停")));
    saved.entry(1,2,"anchor",5)?.track_follow(8,end,Some(now()))?;
    assert_eq!(saved.due_follow(1,end)?.unwrap().0,8);
    saved.finish_follow(1,8)?;
    db.execute_batch("DROP TRIGGER reject_extension")?;
    saved.entry(1,2,"anchor",6)?.track_follow(7,end+30,None)?;
    assert!(saved.due_follow(1,end+89)?.is_none());
    assert_eq!(saved.due_follow(1,end+90)?.unwrap().0,7);
    Ok(())
}

// 延期意图保存和旧计划清理同时失败，内存仍须禁止旧目标提前取关，并保留其他目标的可执行性。
#[tokio::test]
async fn failed_extension_intent_and_cleanup_block_old_task_in_memory() -> Result<()> {
    let dir=TestLedgerDir::new("blocked-extension");
    let mut ledger=Ledger::open(&dir.0)?;
    let end=now()+300;
    let entry=ledger.entry(1,2,"anchor",3)?;
    entry.track_follow(7,end,Some(now()))?;
    entry.track_follow(8,end+1,Some(now()))?;
    let db=crate::database::open(&dir.0)?;
    db.execute_batch("CREATE TRIGGER reject_intent BEFORE INSERT ON follow_extensions
        BEGIN SELECT RAISE(ABORT,'intent unavailable'); END;
        CREATE TRIGGER reject_cleanup BEFORE DELETE ON lottery_follows
        BEGIN SELECT RAISE(ABORT,'cleanup unavailable'); END;")?;
    assert!(entry.track_follow(7,end+90,None).is_err());
    assert!(ledger.due_follow(1,end)?.is_none());
    assert_eq!(ledger.due_follow(1,end+1)?.unwrap().0,8);
    db.execute_batch("DROP TRIGGER reject_intent; DROP TRIGGER reject_cleanup")?;
    ledger.finish_follow(1,8)?;
    ledger.entry(1,2,"anchor",4)?.track_follow(7,end+30,None)?;
    let saved=Ledger::open(&dir.0)?;
    assert!(saved.due_follow(1,end+89)?.is_none());
    assert_eq!(saved.due_follow(1,end+90)?.unwrap().0,7);
    Ok(())
}

// 缺开奖秒的已参与记录先退出主动补查，重启后补齐时间只能恢复原有窗口，既有中奖终态不能倒退。
#[tokio::test]
async fn joined_without_end_recovers_only_original_draw_window() -> Result<()> {
    let dir=TestLedgerDir::new("missing-end");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],result_check_enabled:true,..Default::default()});
    let room=configured_room(&cfg,2);
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new(String::new(),stop.clone())?;
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let end=now()+120;
    for id in 3..=6 {
        handle_lottery(&api,&cfg,1,&room,"red",json!({"lot_id":id,"user_status":1}),&mut ledger,&view,&stop).await?;
    }
    handle_lottery(&api,&cfg,1,&room,"red",json!({"lot_id":3,"end_time":end}),&mut ledger,&view,&stop).await?;
    assert_eq!(ledger.expire_results(now())?,3);
    drop(ledger);
    let mut ledger=Ledger::open(&dir.0)?;
    ledger.attach_view(view.clone());
    let mut schedule=ResultSchedule::default();
    let config=cfg.lock().unwrap().config.clone();
    assert!(schedule.next(&config,&view.lock().unwrap(),1,end-1).is_none());
    for (id,time) in [(4,end-1),(5,now()-crate::ledger::RESULT_RECOVERY_SECONDS)] {
        handle_lottery(&api,&cfg,1,&room,"red",json!({"lot_id":id,"end_time":time,"user_status":1}),&mut ledger,&view,&stop).await?;
    }
    assert_eq!(schedule.next(&config,&view.lock().unwrap(),1,end-1).unwrap().id,4);
    assert_eq!(ledger.find(1,2,"red",5).unwrap().status,"result_unknown");
    assert!(view.lock().unwrap().notifications.is_empty());
    apply_result(&mut ledger,1,2,"red",&json!({"lot_id":6,"winner_list":[{"uid":1}]}),&view,&cfg)?;
    handle_lottery(&api,&cfg,1,&room,"red",json!({"lot_id":6,"end_time":end,"user_status":1}),&mut ledger,&view,&stop).await?;
    let saved=Ledger::open(&dir.0)?;
    assert_eq!(saved.find(1,2,"red",3).unwrap().end,end);
    assert_eq!(saved.find(1,2,"red",4).unwrap().status,"joined");
    assert_eq!(saved.find(1,2,"red",6).unwrap().status,"win");
    Ok(())
}

// 服务端确认已参与时，随后出现的关注条件只可延长原目标任务；没有本程序新增关注时间不能创建新任务。
#[tokio::test]
async fn rediscovered_join_extends_existing_follow_only() -> Result<()> {
    let dir=TestLedgerDir::new("extend-follow");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],..Default::default()});
    let mut room=configured_room(&cfg,2);room.anchor=7;
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new(String::new(),stop.clone())?;
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let end=now()+300;
    ledger.entry(1,2,"anchor",4)?.track_follow(7,end,Some(now()))?;
    for data in [json!({"id":5,"status":2,"end_time":end+90}),json!({"id":5,"require_type":1})] {
        handle_lottery(&api,&cfg,1,&room,"anchor",data,&mut ledger,&view,&stop).await?;
    }
    let saved=Ledger::open(&dir.0)?;
    assert!(saved.due_follow(1,end)?.is_none());
    assert_eq!(saved.due_follow(1,end+90)?.unwrap().0,7);
    Ok(())
}

// 关注对象存在冲突会阻止续期，但与已明确的本人中奖分开判断，分别覆盖既有记录和首次发现。
#[tokio::test]
async fn sender_conflict_does_not_discard_an_independent_win() -> Result<()> {
    let dir=TestLedgerDir::new("follow-conflict");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],..Default::default()});
    let room=configured_room(&cfg,2);
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new(String::new(),stop.clone())?;
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let end=now()+300;
    ledger.entry(1,2,"red",4)?.track_follow(8,end,Some(now()))?;
    for id in [5,6] {
        if id==5 {ledger.put(Record{kind:"red".into(),end:end+90,id,..sample_row()})?;}
        let data=json!({"lot_id":id,"end_time":end+90,"user_status":1,"join_requirement":1,
            "sender_uid":8,"sender_info":{"uid":9},"winner_list":[{"uid":1}]});
        handle_lottery(&api,&cfg,1,&room,"red",data,&mut ledger,&view,&stop).await?;
        assert_eq!(ledger.find(1,2,"red",id).unwrap().status,"win");
    }
    assert_eq!(ledger.due_follow(1,end)?.unwrap().0,8);
    assert!(view.lock().unwrap().logs.iter().any(|line|line.contains("核对关注对象")));
    Ok(())
}

// 先让预登记失败以证明不得发送，再让成功发送后的回执超限，检查重启后既不重发关注，也不自动取关。
#[tokio::test]
async fn follow_reply_lost_requires_review() -> Result<()> {
    let dir=TestLedgerDir::new("review-follow");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],auto_anchor:true,auto_follow:true,auto_unfollow:true,..Default::default()});
    let mut room=configured_room(&cfg,2);room.anchor=7;
    let stop=Arc::new(AtomicBool::new(false));
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let server=local_server(|req,_| if req.starts_with("POST ") {json!("x".repeat(2*1024*1024))} else {json!({"mid":0,"attribute":0})});
    let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    let anchor=json!({"id":3,"end_time":now()+300,"join_type":0,"require_type":1,"award_name":"鲜花"});
    let db=crate::database::open(&dir.0)?;
    db.execute_batch("CREATE TRIGGER reject_review BEFORE INSERT ON follow_reviews
        BEGIN SELECT RAISE(ABORT,'review unavailable'); END;")?;
    assert!(handle_lottery(&api,&cfg,1,&room,"anchor",anchor.clone(),&mut ledger,&view,&stop).await.is_err());
    assert!(server.requests.lock().unwrap().iter().all(|s|s.starts_with("GET ")));
    db.execute_batch("DROP TRIGGER reject_review")?;
    handle_lottery(&api,&cfg,1,&room,"anchor",anchor.clone(),&mut ledger,&view,&stop).await?;
    drop(ledger);
    let mut saved=Ledger::open(&dir.0)?;
    assert_eq!(saved.follow_reviews(1)?,[7]);
    assert!(saved.follow_reviews(2)?.is_empty());
    handle_lottery(&api,&cfg,1,&room,"anchor",anchor,&mut saved,&view,&stop).await?;
    saved.entry(1,2,"anchor",3)?.track_follow(7,now(),None)?;
    assert!(saved.due_follow(1,now()+1000)?.is_none());
    assert_eq!(server.requests.lock().unwrap().iter().filter(|s|s.starts_with("POST ")).count(),1);
    Ok(())
}

// 缺少 CSRF 导致取关在发送前失败，当前目标要推迟复查，让下一条到期目标获得处理机会。
#[tokio::test]
async fn unsent_unfollow_failure_yields_to_next_target() -> Result<()> {
    let dir=TestLedgerDir::new("retry-follow");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{auto_unfollow:true,..Default::default()});
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let time=now();
    for target in [7,8] {ledger.entry(1,2,"anchor",3)?.track_follow(target,time-8+target,Some(time-90))?;}
    let server=local_server(move |_,_|json!({"mid":7,"attribute":2,"mtime":time-90}));
    let api=Api::new(String::new(),Arc::new(AtomicBool::new(false)))?.with_test_endpoint(server.endpoint.clone());
    auto_unfollow::process_one(&api,&cfg,1,&ledger,&view,time).await?;
    assert_eq!(ledger.due_follow(1,time+5)?.unwrap().0,8);
    assert_eq!(ledger.due_follow(1,time+600)?.unwrap().0,7);
    Ok(())
}

// 收到服务器响应时原场次已经过期。排队后再解析时间，补查期限也必须从原开奖时刻算起。
#[test]
fn expired_server_draw_does_not_get_a_new_recovery_window() {
    let mut data=json!({"end_time":100000,"current_timestamp":190000});
    freeze_lottery_time(&mut data,190000);
    let row=Record{end:policy::end_at_at(&data,190001),..sample_row()};
    assert_eq!(row.end,100000);
    assert_eq!(row.result_deadline(),186400);
    assert!(!ResultSchedule::default().ready(&Config::default(),&row,190000));
}

// 历史展示推断为电池，最新详情却为鲜花奖池，分别检查仅参与词与排除词都只依赖本轮完整资料。
#[tokio::test]
async fn old_battery_title_cannot_allow_or_block_a_new_gift_pool() -> Result<()> {
    let dir=TestLedgerDir::new("current-pool");
    let mut ledger=Ledger::open(&dir.0)?;
    let end=now()+300;
    let old=crate::lottery_info::LotteryInfo::capture("red","",&json!({"rp_type":3}));
    ledger.put(Record{kind:"red".into(),status:"skipped".into(),title:"人气红包".into(),end,info:old,..sample_row()})?;
    let cfg=runtime_config(Config{rooms:vec![2],auto_red:true,include_keywords:"电池".into(),..Default::default()});
    let mut room=configured_room(&cfg,2);room.anchor=7;
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let stop=Arc::new(AtomicBool::new(false));
    let gift=json!({"lot_id":3,"rp_type":0,"end_time":end,"receive_type":0,"join_requirement":0,
        "awardList":[{"giftName":"鲜花"}]});
    let detail=gift.clone();
    let server=local_server(move |req,_| {
        if req.contains("RedPocketGetInfo") {return json!({"list":[detail]});}
        assert!(req.starts_with("POST ") && req.contains("RedPocketDraw"));
        json!({})
    });
    let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    handle_lottery(&api,&cfg,1,&room,"red",gift.clone(),&mut ledger,&view,&stop).await?;
    assert!(ledger.find(1,2,"red",3).unwrap().detail.contains("未命中仅参与关键词"));
    assert_eq!(server.requests.lock().unwrap().len(),1);
    {
        let mut config=cfg.lock().unwrap();
        config.include_keywords="鲜花".into();
        config.exclude_keywords="电池".into();
    }
    handle_lottery(&api,&cfg,1,&room,"red",gift,&mut ledger,&view,&stop).await?;
    assert_eq!(ledger.find(1,2,"red",3).unwrap().status,"joined");
    assert_eq!(server.requests.lock().unwrap().iter().filter(|r|r.starts_with("POST ")).count(),1);
    Ok(())
}

// 核对关注关系期间天选已经开奖，红包也更换了奖品。复核应只提醒一次中奖，并让两种关键词规则都检查新奖池。
#[tokio::test]
async fn relation_recheck_credits_winner_once_and_filters_the_new_pool() -> Result<()> {
    let dir=TestLedgerDir::new("recheck");
    let mut ledger=Ledger::open(&dir.0)?;
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    ledger.attach_view(view.clone());
    let cfg=runtime_config(Config{rooms:vec![2],auto_red:true,auto_anchor:true,result_check_enabled:false,
        exclude_keywords:"兑换券".into(),..Default::default()});
    let mut room=configured_room(&cfg,2);room.anchor=7;
    let end=now()+300;
    let server=local_server(move |req,_| {
        assert!(req.starts_with("GET "),"复核后不应提交：{req}");
        if req.contains("/x/relation?") {return json!({"attribute":2,"mid":7});}
        if req.contains("Anchor/Check") {return json!({"id":3,"status":2,"award_users":[{"uid":1}]});}
        let gift=if req.contains("RedPocketGetInfo") {"鲜花"} else {assert!(req.contains("RedPocketActiveList"));"兑换券"};
        json!({"list":[{"lot_id":4,"end_time":end,"rp_type":3,"receive_type":0,"join_requirement":1,
            "sender_uid":8,"awardList":[{"giftName":gift}]}]})
    });
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    let anchor=json!({"id":3,"end_time":end,"join_type":0,"require_type":1,"award_name":"实物"});
    handle_lottery(&api,&cfg,1,&room,"anchor",anchor,&mut ledger,&view,&stop).await?;
    assert_eq!(ledger.find(1,2,"anchor",3).unwrap().status,"win");
    apply_result(&mut ledger,1,2,"anchor",&json!({"id":3,"status":2,"award_users":[{"uid":1}]}),&view,&cfg)?;
    assert_eq!(view.lock().unwrap().notifications.iter().filter(|n|matches!(n.kind,crate::notification::Kind::Win(_))).count(),1);
    let red=json!({"lot_id":4,"end_time":end});
    handle_lottery(&api,&cfg,1,&room,"red",red.clone(),&mut ledger,&view,&stop).await?;
    let skipped=ledger.find(1,2,"red",4).unwrap();
    assert_eq!(skipped.status,"skipped");assert!(skipped.detail.contains("排除"));
    assert!(skipped.info.awards.contains("兑换券"));
    {let mut current=cfg.lock().unwrap();current.exclude_keywords.clear();current.include_keywords="鲜花".into();}
    handle_lottery(&api,&cfg,1,&room,"red",red,&mut ledger,&view,&stop).await?;
    assert!(ledger.find(1,2,"red",4).unwrap().detail.contains("未命中"));
    assert_eq!(Ledger::open(&dir.0)?.find(1,2,"anchor",3).unwrap().status,"win");
    assert_eq!(server.requests.lock().unwrap().len(),8);
    Ok(())
}

// 已知奖池在复核时消失或别名冲突，不能沿用旧名称。把排除词放到展示截断点之后，确保筛选仍能读到。
#[test]
fn pool_recheck_rejects_missing_or_conflicting_names_and_keeps_full_filter_text() {
    let mut row=Record{kind:"red".into(),title:"人气红包".into(),..sample_row()};
    for fresh in [json!({}),json!({"awards":[{}]}),json!({"awards":[{"gift_name":"花","giftName":"券"}]}),
        json!({"awards":[{"gift_name":"花"}],"award_list":[{"gift_name":"券"}]})] {
        assert!(rechecked_red_title(&mut row,&fresh,"花").is_err());
    }
    let long=format!("{}兑换券","花".repeat(200));
    let title=rechecked_red_title(&mut row,&json!({"rp_type":3,"awards":[{"gift_name":long}]}),"鲜花").unwrap();
    assert!(title.contains("电池红包")&&title.contains("兑换券"));
    assert!(!row.info.awards.contains("兑换券"));
}

// 服务端已收到参与表单后截断正文。重启、手动和定时复核、普通再发现均须保留 uncertain 且不再 POST。
#[tokio::test]
async fn truncated_join_receipt_survives_restart_without_another_post() -> Result<()> {
    let dir = TestLedgerDir::new("truncated-receipt");
    let end = now() + 300;
    let server = local_server_with_body(move |request, _| {
        if request.contains("room_init") { return json!({"room_id":2,"uid":7,"live_status":1}); }
        if request.contains("RedPocketActiveList") || request.contains("RedPocketGetInfo") {
            return json!({"list":[{"lot_id":3,"end_time":end,"rp_type":0,"receive_type":0,"join_requirement":0}]});
        }
        assert!(request.starts_with("POST ") && request.contains("RedPocketDraw"));
        json!({})
    }, |request| request.starts_with("POST "));
    let stop = Arc::new(AtomicBool::new(false));
    let api = Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    let cfg = runtime_config(Config { rooms:vec![2], auto_red:true, ..Default::default() });
    let room = configured_room(&cfg,2);
    let view = Arc::new(Mutex::new(crate::model::View::default()));
    let mut ledger = Ledger::open(&dir.0)?;
    let row = Record { end, kind:"red".into(), status:"found".into(), ..sample_row() };
    let key = result_key(&row);
    let request = || ManualJoin { key, source:2, generation:room.generation, end };
    ledger.put(row)?;
    refresh_join(request(),true,&api,&cfg,1,&mut ledger,&view,&stop).await?;
    assert_eq!(ledger.find(1,2,"red",3).unwrap().status,"uncertain");
    drop(ledger);
    let mut restored = Ledger::open(&dir.0)?;
    assert_eq!(restored.find(1,2,"red",3).unwrap().status,"uncertain");
    for manual in [false,true] {
        assert!(refresh_join(request(),manual,&api,&cfg,1,&mut restored,&view,&stop).await.is_err());
    }
    handle_lottery(&api,&cfg,1,&room,"red",json!({"lot_id":3,"end_time":end}),&mut restored,&view,&stop).await?;
    assert_eq!(restored.find(1,2,"red",3).unwrap().status,"uncertain");
    assert_eq!(server.requests.lock().unwrap().iter().filter(|req| req.starts_with("POST ")).count(),1);
    Ok(())
}

#[tokio::test]
async fn accepted_join_save_failure_reports_receipt_and_keeps_deduplication() -> Result<()> {
    let dir=TestLedgerDir::new("join-receipt");
    let db=crate::database::open(&dir.0)?;
    // 只让已参与回执的同事务日志写入失败，保留发送前已提交的待确认记录。重开账本后仍应阻止再次提交。
    db.execute_batch("CREATE TRIGGER fail_receipt BEFORE INSERT ON operation_logs WHEN NEW.status='joined'
        BEGIN SELECT raise(ABORT,'receipt failure'); END;")?;
    let mut ledger=Ledger::open(&dir.0)?;
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    ledger.attach_view(view.clone());
    let cfg=runtime_config(Config{rooms:vec![2],auto_red:true,..Default::default()});
    let room=configured_room(&cfg,2);
    let end=now()+300;
    let server=local_server(move |req,_| {
        if req.contains("room_init") {return json!({"room_id":2,"uid":7,"live_status":1});}
        if req.contains("RedPocketActiveList")||req.contains("RedPocketGetInfo") {
            return json!({"list":[{"lot_id":3,"end_time":end,"rp_type":0,"receive_type":0,"join_requirement":0}]});
        }
        assert!(req.starts_with("POST ")&&req.contains("RedPocketDraw"));json!({})
    });
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    ledger.put(Record{end,kind:"red".into(),status:"found".into(),..sample_row()})?;
    let req=||ManualJoin{key:ResultKey::from_parts(1,2,"red",3),source:2,generation:room.generation,end};
    let error=refresh_join(req(),true,&api,&cfg,1,&mut ledger,&view,&stop).await.unwrap_err();
    assert!(error.is::<ReceiptSaveFailed>(),"{error:#}");
    log_refresh_error(&view,true,req().key,error);
    let state=view.lock().unwrap();
    assert_eq!(state.records[0].status,"uncertain");
    assert!(state.logs.iter().any(|log|log.contains("接口已接受参与")&&log.contains("保存失败")&&log.contains("核对平台记录")));
    assert!(!state.logs.iter().any(|log|log.contains("已取消")));
    drop(state);
    let mut restored=Ledger::open(&dir.0)?;
    assert_eq!(restored.rows[0].status,"uncertain");
    assert!(refresh_join(req(),false,&api,&cfg,1,&mut restored,&view,&stop).await.is_err());
    assert_eq!(server.requests.lock().unwrap().iter().filter(|r|r.starts_with("POST ")).count(),1);
    Ok(())
}

// 每次检查退避到期前一秒及到期当秒。换场后停止用房间接口查原场次，迟到的首次补查跳过开头的短间隔。
#[test]
fn result_delays_and_replacement() {
    let cfg = Config::default();
    let row = sample_row();
    let mut schedule = ResultSchedule::default();
    schedule.update(&cfg);
    let mut time = row.end;
    for delay in [3, 9, 60, 120, 300, 600, 1800, 3600, 3600] {
        schedule.started(&row, time, 30);
        time += delay;
        assert!(!schedule.ready(&cfg, &row, time - 1));
        assert!(schedule.ready(&cfg, &row, time));
    }
    schedule.replaced.insert(result_key(&row));
    assert!(!schedule.ready(&cfg, &row, time));
    let late = Record { id: 9, ..row };
    schedule.started(&late, 300, 30);
    schedule.started(&late, 360, 30);
    assert!(!schedule.ready(&cfg, &late, 479));
    assert!(schedule.ready(&cfg, &late, 480));
}

// 剩余补查窗口短于固定查询间隔。让请求在排队时进入冷却，验证未发出的请求不会耗掉最后一次补查机会。
#[tokio::test]
async fn cooldown_during_pacing_keeps_the_last_result_window() -> Result<()> {
    let server=local_server(|req,_| {
        if req.contains("prime") {return json!({});}
        assert!(req.contains("RedPocketGetWinners"));
        json!({"lot_id":3,"winner_list":[{"uid":1}]})
    });
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new(String::new(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    api.get(LIVE,"/prime",&[]).await?;
    api.set_request_gap_ms(1500);
    let cfg=runtime_config(Config{result_backoff:false,result_check_seconds:3600,..Default::default()});
    let row=Record{kind:"red".into(),end:now()-crate::ledger::RESULT_RECOVERY_SECONDS+600,..sample_row()};
    let view=Arc::new(Mutex::new(crate::model::View{records:vec![row],..Default::default()}));
    let (work,_rx)=mpsc::channel(4);
    let (tx,mut results)=mpsc::channel(4);
    let monitor=monitor_rooms(&cfg,&api,1,&stop,&view,work,tx);
    tokio::pin!(monitor);
    assert!(tokio::time::timeout(Duration::from_millis(100),&mut monitor).await.is_err());
    api.set_test_cooldown_until(now()+60);
    tokio::select! {
        result=&mut monitor=>panic!("monitor stopped early: {result:?}"),
        observed=locally_observed(||view.lock().unwrap().logs.iter().any(|e|e.contains("风控冷却")))=>observed?,
    }
    assert_eq!(server.requests.lock().unwrap().len(),1);
    api.set_test_cooldown_until(0);
    let event=tokio::time::timeout(Duration::from_secs(4),async {
        tokio::select! {result=&mut monitor=>panic!("monitor stopped early: {result:?}"),event=results.recv()=>event}
    }).await?;
    assert!(matches!(event,Some(Work::Result{kind,value,..}) if kind=="red"&&value["lot_id"]==3));
    stop.store(true,Ordering::Relaxed);
    tokio::time::timeout(Duration::from_secs(1),monitor).await??;
    assert_eq!(server.requests.lock().unwrap().len(),2);
    Ok(())
}

// 第一页请求到达服务端后才关闭补查。保留一个未命中的候选，确保第二页因开关关闭而取消。
#[tokio::test]
async fn history_processes_a_sent_page_after_disable_but_cancels_the_next_page() -> Result<()> {
    let cfg=runtime_config(Config{rooms:vec![2],..Default::default()});
    let live=cfg.clone();
    let server=local_server(move |req,_| {
        assert!(req.contains("Anchor/AwardRecord?page=1 "));
        live.lock().unwrap().result_check_enabled=false;
        json!({"page_count":2,"list":[{"uid":1,"anchor_uid":8,"id":3}]})
    });
    let mut room=configured_room(&cfg,2);room.checked=true;room.anchor=8;
    let row=Record{end:now()-1,..sample_row()};
    let pending=award_history::candidates(&[row.clone(),Record{id:4,..row}],&[room],1,now());
    let api=Api::new(String::new(),Arc::new(AtomicBool::new(false)))?.with_test_endpoint(server.endpoint.clone());
    let (tx,mut rx)=mpsc::channel(4);
    let (sent_at,outcome)=award_history::recover(result_api(&api,&cfg),1,pending,tx).await;
    assert!(sent_at.is_some());
    assert!(outcome.unwrap_err().is::<LocalCancellation>());
    assert!(matches!(rx.try_recv(),Ok(Work::Result{room:2,value,..}) if value["id"]==3));
    assert_eq!(server.requests.lock().unwrap().len(),1);
    Ok(())
}

// 开播通知要求同一房间、同一主播从非直播转为直播。开场弹幕可提示发现活动，内外编号冲突或跨房间时丢弃。
#[test]
fn discovery_and_live_transitions_are_scoped() {
    let cfg = Config {offline_red: true, ..Default::default()};
    let mut room = Room::new(2);
    let status = |anchor, live| RoomInfo {id: 2, anchor, live, name: String::new(), title: None, live_time: None};
    assert!(!went_live(&room, &status(7,1)));
    apply_room_info(&mut room, status(7,2), &cfg, 100);
    assert_eq!(room.due(), 0);
    assert!(!went_live(&room, &status(8,1)));
    assert!(went_live(&room, &status(7,1)));
    apply_room_info(&mut room, status(7,1), &cfg, 101);
    assert!(!went_live(&room, &status(7,1)));
    room.red_next=300; room.next=200;
    assert_eq!(room.due(), 200);
    let cmd = "POPULARITY_RED_POCKET_V2_START";
    let hint = socket_hint(&room,cmd,&json!({"lotInfo":{"lot_id":3,"time":40}}));
    assert!(matches!(hint,Some(Work::Hint{kind:"red",value,..}) if value["lot_id"]==3 && value.get("time").is_none() && num(&value["end_time"])>now()));
    assert!(socket_hint(&room,cmd,&json!({"lot_id":4,"lot_info":{"lot_id":3}})).is_none());
    assert!(socket_hint(&room,cmd,&json!({"lot_id":3,"room_id":7})).is_none());
    assert!(socket_hint(&room,"ANCHOR_LOT_END",&json!({"id":3})).is_none());
}

// 手动参与可跳过自动参与开关，仍受关注权限和关键词限制。只有明确未关注时，关系目标才允许用零占位。
#[test]
fn manual_and_automatic_guards_share_filters() {
    let cfg=runtime_config(Config{rooms:vec![2],..Default::default()});
    let mut room=configured_room(&cfg,2);
    let allowed=|r:&Room,follow|write_guard(&cfg,r,"anchor","奖品",now()+120,follow,&json!({"require_type":0})).is_ok();
    assert!(!allowed(&room,false));
    room.manual=true;
    assert!(allowed(&room,false));
    assert!(!allowed(&room,true));
    cfg.lock().unwrap().exclude_keywords="奖品".into();
    assert!(!allowed(&room,false));
    for data in [json!({}),json!({"attribute":128}),json!({"attribute":0,"mid":7})] {
        assert!(relation_status(&data,9).is_err());
    }
    assert!(!relation_status(&json!({"attribute":0,"mid":9}),9).unwrap());
    for zero in [json!(0),json!("0")] {
        assert!(!relation_status(&json!({"attribute":"0","mid":zero}),9).unwrap());
        assert!(relation_status(&json!({"attribute":2,"mid":zero}),9).is_err());
    }
    for mid in [json!(null),json!(false),json!("bad"),json!(-1)] {
        assert!(relation_status(&json!({"attribute":0,"mid":mid}),9).is_err());
    }
}

fn captain_packet(end:u64,rp:u64)->Value {
    json!({"room_id":2,"lot_id":29201524,"end_time":end,"sender_uid":8,"rp_type":rp,
        "join_requirement":1,"receive_type":0,"total_price":980500,"awards":[{"gift_name":"0.1折上舰","num":5}]})
}

// 详情明确为空，先重新拉取活动列表，再查关注关系，关注后再次核对。重复发现不能重发。
#[tokio::test]
async fn captain_empty_detail_rechecks_before_follow_and_draw() -> Result<()> {
    for (rp,target) in [(0,8),(5,7)] {
        let dir=TestLedgerDir::new("captain-join");
        let mut ledger=Ledger::open(&dir.0)?;
        let cfg=runtime_config(Config{rooms:vec![2],auto_red:true,auto_follow:true,auto_unfollow:true,
            include_keywords:"舰长红包".into(),..Default::default()});
        let mut room=configured_room(&cfg,2);room.anchor=7;
        let view=Arc::new(Mutex::new(crate::model::View::default()));
        let stop=Arc::new(AtomicBool::new(false));
        let end=now()+300;
        let server=local_server(move |req,_| {
            if req.contains("RedPocketGetInfo") {return json!({"lot_info":null});}
            if req.contains("RedPocketActiveList") {return json!({"list":[{"lot_id":99},captain_packet(end,rp)]});}
            if req.contains("/x/relation?") {return json!({"attribute":0,"mid":0});}
            json!({})
        });
        let api=Api::new("bili_jct=mock; DedeUserID=1".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
        for _ in 0..2 {
            handle_lottery(&api,&cfg,1,&room,"red",captain_packet(end,rp),&mut ledger,&view,&stop).await?;
        }
        let row=ledger.find(1,2,"red",29201524).unwrap();
        assert_eq!(row.display_title(),"舰长红包");
        assert_eq!(row.status,"joined","{}",row.detail);
        assert_eq!(ledger.due_follow(1,end)?.unwrap().0,target);
        let requests=server.requests.lock().unwrap();
        assert_eq!(requests.len(),6,"{requests:?}");
        assert!(requests[0].contains("RedPocketGetInfo?room_id=2&lot_id=29201524 "));
        assert!(requests[1].contains("RedPocketActiveList?room_id=2 "));
        assert!(requests[2].contains(&format!("/x/relation?fid={target} ")));
        assert!(requests[3].starts_with("POST ") && if rp==5 {requests[3].contains("fid=7&act=1")} else {
            requests[3].contains("FollowSender")&&requests[3].contains("target_uid=8&")
        });
        assert!(requests[4].contains("RedPocketActiveList?room_id=2 "));
        assert!(requests[5].contains("RedPocketDraw")&&requests[5].contains("room_id=2&lot_id=29201524&"));
    }
    Ok(())
}

// 每项只破坏详情或二次列表的一种证据，核对最多读取次数，同时确认关注关系查询与全部写入都未发生。
#[tokio::test]
async fn captain_refuses_unconfirmed_or_changed_activity_before_writes() -> Result<()> {
    let end=now()+300;
    let packet=captain_packet(end,5);
    let changed=|key:&str,value:Value| {let mut item=packet.clone();item[key]=value;item};
    let wrong=changed("lot_id",json!(123));
    let empty=json!({"lot_info":null});
    let valid=json!({"list":[packet]});
    let mut cases=vec![
        (json!({"lot_info":[wrong]}),valid.clone(),1),
        (json!({"lot_info":[packet,packet]}),valid.clone(),1),
        (json!({"lot_info":null,"need_pay":true}),valid.clone(),1),
        (empty.clone(),json!({"list":[wrong]}),2),
        (empty.clone(),json!({"list":[packet,packet]}),2),
        (empty.clone(),json!({"room_id":3,"list":[packet]}),2),
    ];
    for (key,value) in [("room_id",json!(99)),("sender_uid",json!(9)),("rp_type",json!(0)),
        ("join_requirement",json!(0)),("receive_type",json!(1)),("end_time",json!(0)),("lot_status",json!(2)),
        ("need_buy",json!(true)),("gift_num",json!(1)),("awards",json!([{"gift_name":"1折上舰"}]))] {
        cases.push((empty.clone(),json!({"list":[changed(key,value)]}),2));
    }
    for (detail,list,reads) in cases {
        let dir=TestLedgerDir::new("captain-unsafe");
        let mut ledger=Ledger::open(&dir.0)?;
        let cfg=runtime_config(Config{rooms:vec![2],auto_red:true,auto_follow:true,..Default::default()});
        let mut room=configured_room(&cfg,2);room.anchor=7;
        let view=Arc::new(Mutex::new(crate::model::View::default()));
        let stop=Arc::new(AtomicBool::new(false));
        let server=local_server(move |req,_| if req.contains("RedPocketGetInfo") {detail.clone()} else {list.clone()});
        let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
        handle_lottery(&api,&cfg,1,&room,"red",packet.clone(),&mut ledger,&view,&stop).await?;
        let row=ledger.find(1,2,"red",29201524).unwrap();
        assert_eq!(row.status,"skipped");
        assert_eq!(row.display_title(),"舰长红包");
        let requests=server.requests.lock().unwrap();
        assert_eq!(requests.len(),reads,"{requests:?}");
        assert!(requests.iter().all(|r|r.starts_with("GET ")&&!r.contains("/x/relation")));
    }
    Ok(())
}

// 分别覆盖关注主播和发包人。两场红包共用同一目标，重启后仍须等最后一场开奖，并按原账号检查任务。
#[tokio::test]
async fn auto_unfollow_joins_red_and_waits_for_last_draw_across_restart() -> Result<()> {
    for (rp,target) in [(3,7),(0,8)] {
        let dir=TestLedgerDir::new("follow-red");
        let mut ledger=Ledger::open(&dir.0)?;
        let view=Arc::new(Mutex::new(crate::model::View::default()));
        let cfg=runtime_config(Config{rooms:vec![2],auto_red:true,auto_follow:true,auto_unfollow:true,..Default::default()});
        let mut room=configured_room(&cfg,2);room.anchor=7;
        let end=now()+300;
        let followed=AtomicBool::new(false);
        let server=local_server(move |req,_| {
            if req.contains("/x/relation?") {
                assert!(req.contains(&format!("fid={target} ")));
                return if followed.load(Ordering::Relaxed) {json!({"mid":target,"attribute":2,"mtime":now()})} else {json!({"mid":0,"attribute":0})};
            }
            if req.starts_with("POST ") {
                if !req.contains("RedPocketDraw") {followed.store(true,Ordering::Relaxed);}
                return json!({});
            }
            json!({"list":[{"lot_id":4,"end_time":end,"rp_type":rp,"receive_type":0,"join_requirement":1,"sender_uid":8},
                {"lot_id":5,"end_time":end+90,"rp_type":rp,"receive_type":0,"join_requirement":1,"sender_uid":8}]})
        });
        let stop=Arc::new(AtomicBool::new(false));
        let api=Api::new("bili_jct=mock; DedeUserID=1".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
        for (id,ends) in [(4,end),(5,end+90)] {
            handle_lottery(&api,&cfg,1,&room,"red",json!({"lot_id":id,"end_time":ends}),&mut ledger,&view,&stop).await?;
            assert_eq!(ledger.find(1,2,"red",id).unwrap().status,"joined");
        }
        drop(ledger);
        let ledger=Ledger::open(&dir.0)?;
        assert!(ledger.due_follow(1,end)?.is_none());
        assert!(ledger.due_follow(2,end+90)?.is_none());
        cfg.lock().unwrap().auto_unfollow=false;
        auto_unfollow::process_one(&api,&cfg,1,&ledger,&view,end+90).await?;
        assert_eq!(ledger.due_follow(1,end+90)?.unwrap().0,target);
        cfg.lock().unwrap().auto_unfollow=true;
        auto_unfollow::process_one(&api,&cfg,1,&ledger,&view,end+90).await?;
        assert!(ledger.due_follow(1,end+90)?.is_none());
        let requests=server.requests.lock().unwrap();
        let writes=requests.iter().filter(|r|r.starts_with("POST ")).collect::<Vec<_>>();
        assert_eq!(writes.len(),4);
        assert!(if rp==3 {writes[0].contains("fid=7&act=1")} else {writes[0].contains("FollowSender")&&writes[0].contains("target_uid=8&")});
        assert!(writes[1..3].iter().all(|r|r.contains("RedPocketDraw")));
        assert!(writes[3].contains(&format!("fid={target}&act=2")));
    }
    Ok(())
}

// 新增关注已成功，参与前复核却发现天选换场。是否登记取关取决于关注时的设置，与参与是否成功无关。
#[tokio::test]
async fn auto_unfollow_anchor_recheck_failure_keeps_only_opted_in_tasks() -> Result<()> {
    let dir=TestLedgerDir::new("follow-anchor");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{rooms:vec![2],auto_anchor:true,auto_follow:true,..Default::default()});
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let end=now()+180;
    let server=local_server(|req,_| {
        if req.contains("/x/relation?") {return json!({"mid":"0","attribute":"0"});}
        if req.contains("Anchor/Check") {return json!({"id":99});}
        assert!(req.starts_with("POST /x/relation/modify "));
        json!({})
    });
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new("bili_jct=mock".into(),stop.clone())?.with_test_endpoint(server.endpoint.clone());
    for (id,enabled) in [(3,false),(4,true)] {
        cfg.lock().unwrap().auto_unfollow=enabled;
        let mut room=configured_room(&cfg,2);room.anchor=id+10;
        let anchor=json!({"id":id,"end_time":end,"join_type":0,"require_type":1,"award_name":"鲜花"});
        handle_lottery(&api,&cfg,1,&room,"anchor",anchor,&mut ledger,&view,&stop).await?;
        assert!(ledger.find(1,2,"anchor",id).unwrap().detail.contains("活动已更换"));
        assert_eq!(ledger.due_follow(1,end)?.map(|t|t.0),enabled.then_some(room.anchor));
    }
    assert_eq!(server.requests.lock().unwrap().iter().filter(|s|s.contains("act=1&")).count(),2);
    Ok(())
}

#[tokio::test]
async fn auto_unfollow_preserves_existing_or_changed_follows_and_checks_live_switch() -> Result<()> {
    let dir=TestLedgerDir::new("preserve-follow");
    let mut ledger=Ledger::open(&dir.0)?;
    let cfg=runtime_config(Config{auto_unfollow:true,..Default::default()});
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let created=now()-300;
    let entry=ledger.entry(1,2,"anchor",3)?;
    // 既有关注不建任务。后续模拟关系已消失、发生变化或无法核实，最后一项在查完关系、发送取关前关闭开关。
    entry.track_follow(7,created+60,None)?;
    assert!(ledger.due_follow(1,now())?.is_none());
    for target in 8..=13 {ledger.entry(1,2,"anchor",target)?.track_follow(target,created+target,Some(created))?;}
    let shared=cfg.clone();
    let server=local_server(move |req,_| {
        assert!(req.starts_with("GET "));
        let mid=req.split("fid=").nth(1).unwrap().split_whitespace().next().unwrap().parse::<u64>().unwrap();
        match mid {
            8=>json!({"mid":0,"attribute":0}),
            9=>json!({"mid":9,"attribute":2,"mtime":created+60}),
            10=>json!({"mid":10,"attribute":2,"mtime":created,"special":1}),
            11=>json!({"mid":11,"attribute":2}),
            12=>json!({"mid":99,"attribute":2,"mtime":created}),
            _=>{shared.lock().unwrap().auto_unfollow=false;json!({"mid":13,"attribute":2,"mtime":created})}
        }
    });
    let api=Api::new("bili_jct=mock".into(),Arc::new(AtomicBool::new(false)))?.with_test_endpoint(server.endpoint.clone());
    for _ in 8..=13 {auto_unfollow::process_one(&api,&cfg,1,&ledger,&view,now()).await?;}
    assert_eq!(ledger.due_follow(1,now())?,Some((13,created)));
    assert_eq!(server.requests.lock().unwrap().len(),6);
    Ok(())
}

// 模拟七页历史，仅第三页有一条账号和主播都匹配的记录。到达三页上限后仍不能给另一场补写未中。
#[test]
fn history_checks_three_pages_and_only_emits_positive_evidence() {
    let server=local_server(|request,_| {
        assert!(request.contains("Anchor/AwardRecord?page="));
        let uid=if request.contains("page=3 "){1}else{9};
        json!({"page_count":"7","list":[{"uid":uid,"anchor_uid":8,"id":3},{"uid":1,"anchor_uid":9,"id":4}]})
    });
    let cfg=runtime_config(Config {rooms:vec![2],..Default::default()});
    let mut room=configured_room(&cfg,2); room.checked=true; room.anchor=8;
    let row=Record{end:now()-1,..sample_row()};
    let pending=award_history::candidates(&[row.clone(), Record{id:4,..row.clone()}],&[room],1,now());
    let api=Api::new(String::new(),Arc::new(AtomicBool::new(false))).unwrap().with_test_endpoint(server.endpoint.clone());
    let (tx,mut rx)=mpsc::channel(4);
    let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (sent_at, outcome)=rt.block_on(award_history::recover(result_api(&api,&cfg),1,pending,tx));
    outcome.unwrap();
    assert!(sent_at.is_some());
    let Work::Result{room:2,value,..}=rx.try_recv().unwrap() else {panic!()};
    assert_eq!(value["id"],3);
    assert_eq!(lottery_result::apply(&mut row.clone(),&value),Some(Change::Won));
    assert!(rx.try_recv().is_err());
    assert_eq!(server.requests.lock().unwrap().len(),3);
}

#[test]
fn single_join_and_reconciliation() {
    // 让子进程走正式的默认账本路径解析，单独重定向其应用数据目录，避免影响并行测试和用户账本。
    const CHILD:&str="BILI_PARITY_LOCAL_LEDGER";
    if std::env::var_os(CHILD).is_none() {
        let dir=std::env::temp_dir().join(format!("bili-parity-{}-{}",std::process::id(),now()));
        std::fs::create_dir(&dir).unwrap();
        let result=std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","engine::tests::parity::single_join_and_reconciliation"])
            .env(CHILD,&dir).env("LOCALAPPDATA",&dir).output().unwrap();
        assert!(result.status.success(),"{} {}",String::from_utf8_lossy(&result.stdout),String::from_utf8_lossy(&result.stderr));
        assert!(dir.join("BiliLotteryRust/data.db").is_file());
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    let dir=std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
    assert_eq!(crate::store::dir(),dir.join("BiliLotteryRust"));
    assert!(dir.starts_with(std::env::temp_dir())&&!crate::store::dir().exists());
    let end=now()+300;
    let server=local_server(move |req,_| {
        if req.contains("room_init"){return json!({"room_id":2,"uid":7,"live_status":1});}
        if req.contains("Anchor/Check"){return json!({"id":99,"room_id":2});}
        if req.contains("RedPocketActiveList"){return json!({"list":[{"lot_id":3,"end_time":end}]});}
        if req.contains("RedPocketGetInfo"){return json!({"list":[{"lot_id":3,"receive_type":0,"rp_type":0,"join_requirement":0}]});}
        assert!(req.starts_with("POST ")&&req.contains("RedPocketDraw")); json!({})
    });
    let stop=Arc::new(AtomicBool::new(false));
    let api=Api::new("bili_jct=mock".into(),stop.clone()).unwrap().with_test_endpoint(server.endpoint.clone());
    let cfg=runtime_config(Config{rooms:vec![2],..Default::default()});
    let room=configured_room(&cfg,2);
    let view=Arc::new(Mutex::new(crate::model::View::default()));
    let mut ledger=Ledger::load().unwrap(); ledger.attach_view(view.clone());
    let req=|red|ManualJoin{key:ResultKey{uid:1,room:2,red,id:3},source:2,generation:room.generation,end};
    for kind in ["red","anchor"] {
        ledger.put(Record{end,kind:kind.into(),status:"skipped".into(),..sample_row()}).unwrap();
    }
    let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        // 账号不符或自动任务的参与开关已关闭时，在联网前拦截。手动请求仍须核对场次并防止重复提交。
        assert!(refresh_join(req(true),true,&api,&cfg,9,&mut ledger,&view,&stop).await.is_err());
        assert!(refresh_join(req(true),false,&api,&cfg,1,&mut ledger,&view,&stop).await.is_err());
        assert!(server.requests.lock().unwrap().is_empty());
        assert!(refresh_join(req(false),true,&api,&cfg,1,&mut ledger,&view,&stop).await.unwrap_err().to_string().contains("换场"));
        refresh_join(req(true),true,&api,&cfg,1,&mut ledger,&view,&stop).await.unwrap();
        assert_eq!(ledger.find(1,2,"red",3).unwrap().status,"joined");
        assert!(!cfg.lock().unwrap().auto_red);
        assert!(refresh_join(req(true),true,&api,&cfg,1,&mut ledger,&view,&stop).await.is_err());
        cfg.lock().unwrap().auto_red=true;
        handle_lottery(&api,&cfg,1,&room,"red",json!({"lot_id":4,"end_time":end}),&mut ledger,&view,&stop).await.unwrap();
        let failed=ledger.find(1,2,"red",4).unwrap();
        assert_eq!(failed.status,"skipped");assert!(failed.detail.contains("详情未确认"));
        // 模拟超时和明确拒绝两种回执。后续服务端确认已参与时只恢复结果跟踪，不再发送参与请求。
        for (kind,id,error,expected,signal) in [
            ("anchor",5,anyhow::anyhow!("timeout"),"uncertain",json!({"id":5,"status":"2"})),
            ("red",6,crate::api::JoinRejected("拒绝".into()).into(),"rejected",json!({"lot_id":6,"user_status":1}))
        ] {
            let mut row=Record{id,end,kind:kind.into(),..sample_row()};
            finish_join(&mut row,Err(error),true);assert_eq!(row.status,expected);
            ledger.put(row).unwrap();
            handle_lottery(&api,&cfg,1,&room,kind,signal,&mut ledger,&view,&stop).await.unwrap();
            assert_eq!(ledger.find(1,2,kind,id).unwrap().status,"joined");
        }
    });
    assert_eq!(Ledger::load().unwrap().rows,ledger.rows);
    assert_eq!(server.requests.lock().unwrap().iter().filter(|r|r.starts_with("POST ")).count(),1);
}
