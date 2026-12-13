use super::*;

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

#[test]
fn discovery_and_live_transitions_are_scoped() {
    let cfg = Config {offline_red: true, ..Default::default()};
    let mut room = Room::new(2);
    let status = |anchor, live| RoomInfo {id: 2, anchor, live, name: String::new(), title: None};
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
}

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
    rt.block_on(award_history::recover(api,1,pending,tx,cfg)).unwrap();
    let Work::Result{room:2,value,..}=rx.try_recv().unwrap() else {panic!()};
    assert_eq!(value["id"],3);
    assert_eq!(lottery_result::apply(&mut row.clone(),&value),Some(Change::Won));
    assert!(rx.try_recv().is_err());
    assert_eq!(server.requests.lock().unwrap().len(),3);
}

#[test]
fn single_join_and_reconciliation() {
    // 隔离子进程只使用临时目录和回环服务，不读写用户账本。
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
    let req=|red|ManualJoin{key:(1,2,red,3),source:2,generation:room.generation,end};
    for kind in ["red","anchor"] {
        ledger.put(Record{end,kind:kind.into(),status:"skipped".into(),..sample_row()}).unwrap();
    }
    let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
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
