use super::*;
use std::{io::{BufRead,BufReader,Read,Write},net::{TcpListener,TcpStream},sync::{Arc,Mutex,Condvar,atomic::{AtomicBool,Ordering}},thread,time::Instant};
use crate::webdav::tests::Sandbox;

#[derive(Default)]
struct State {
    files:BTreeMap<String,(Vec<u8>,String)>,seq:usize,puts:Vec<(String,usize)>,
    force_status:Option<u16>,weak:bool,missing_etag:bool,ignore_conditions:bool,
    corrupt_sync_size:bool,
    sync_gets:usize,barrier:Option<Arc<GetBarrier>>,wrong_auth:bool,events:Vec<&'static str>,
}
struct GetBarrier { state:Mutex<(usize,bool,bool)>,changed:Condvar }
impl GetBarrier {
    fn new()->Self{Self{state:Mutex::new((0,false,false)),changed:Condvar::new()}}
    fn wait(&self)->Result<(),&'static str>{
        let deadline=Instant::now()+Duration::from_secs(10);
        let mut state=self.state.lock().map_err(|_|"two-device GET barrier lock poisoned")?;
        if state.2{return Err("two-device GET barrier timed out after 10s");}
        state.0+=1;
        if state.0>=2{state.1=true;self.changed.notify_all();return Ok(());}
        loop{
            if state.1{return Ok(());}
            let remaining=deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero(){state.2=true;self.changed.notify_all();return Err("two-device GET barrier timed out after 10s");}
            let (next,result)=self.changed.wait_timeout(state,remaining).map_err(|_|"two-device GET barrier lock poisoned")?;
            state=next;
            if state.1{return Ok(());}
            if result.timed_out(){state.2=true;self.changed.notify_all();return Err("two-device GET barrier timed out after 10s");}
        }
    }
}
pub(crate) struct Fixture { pub config:Config,state:Arc<Mutex<State>>,stop:Arc<AtomicBool>,thread:Option<thread::JoinHandle<()>> }
impl Fixture {
    pub fn new()->Self {
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
        let address=listener.local_addr().unwrap();let state=Arc::new(Mutex::new(State::default()));let shared=state.clone();let stop=Arc::new(AtomicBool::new(false));let stopping=stop.clone();
        let handle=thread::spawn(move||{
            let mut workers=Vec::new();
            while !stopping.load(Ordering::Relaxed){match listener.accept(){
                Ok((stream,_))=>{let state=shared.clone();workers.push(thread::spawn(move||serve(stream,state)));},
                Err(e)if e.kind()==std::io::ErrorKind::WouldBlock=>thread::sleep(Duration::from_millis(2)),
                Err(e)if matches!(e.kind(),std::io::ErrorKind::ConnectionReset|std::io::ErrorKind::ConnectionAborted|std::io::ErrorKind::Interrupted)=>{record_event(&shared,"listener_accept_transient");thread::sleep(Duration::from_millis(2));},
                Err(_)=>{record_event(&shared,"listener_accept_error");break;}
            }}
            for worker in workers{if worker.join().is_err(){record_event(&shared,"worker_panicked");}}
        });
        Self{config:Config{directory:format!("http://{address}/目录%20百分%25/"),username:"fixture".into(),password:"fixture-secret".into(),automatic:false},state,stop,thread:Some(handle)}
    }
    fn body_bytes(&self)->usize {self.state.lock().unwrap().puts.iter().map(|(_,n)|n).sum()}
    fn object_puts(&self)->usize {self.state.lock().unwrap().puts.iter().filter(|(n,_)|n.contains("bili-object-")).count()}
    fn diagnostic(&self)->String {
        let state=self.state.lock().unwrap();
        format!("fixture events=[{}], sync_gets={}, wrong_auth={}",state.events.join(","),state.sync_gets,state.wrong_auth)
    }
    pub fn assert_backup_objects(&self)->usize {
        let state=self.state.lock().unwrap();
        let manifests:Vec<_>=state.files.iter().filter(|(name,_)|name.contains("/bili-backup-")).collect();
        assert!(!manifests.is_empty(),"应发布可恢复备份清单; events=[{}], sync_gets={}, wrong_auth={}",state.events.join(","),state.sync_gets,state.wrong_auth);
        for(_,(bytes,_))in manifests {
            let manifest:Manifest=serde_json::from_slice(bytes).unwrap();manifest.validate().unwrap();
            for c in &manifest.components {
                let suffix=format!("/bili-object-{}.json.gz",c.hash);
                let (_, (object,_))=state.files.iter().find(|(name,_)|name.ends_with(&suffix)).unwrap();
                assert!(object.starts_with(&[0x1f,0x8b]));
                let plain=c.verify(object).unwrap();let _:serde_json::Value=serde_json::from_slice(&plain).unwrap();
            }
        }
        state.puts.iter().filter(|(name,_)|name.contains("/bili-object-")).count()
    }
}
impl Drop for Fixture {fn drop(&mut self){self.stop.store(true,Ordering::Relaxed);if let Some(t)=self.thread.take(){let _=t.join();}}}
fn serve(stream:TcpStream,state:Arc<Mutex<State>>){
    // Windows 的 accept 可能继承监听套接字的非阻塞模式；处理线程必须显式恢复阻塞读取。
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let mut reader=BufReader::new(stream);
    let mut first=String::new();match reader.read_line(&mut first){Ok(0)=>{record_event(&state,"empty_request");return;},Ok(_)=>{},Err(_)=>{record_event(&state,"request_line_read_error");return;}}
    let mut split=first.split_whitespace();let method=split.next().unwrap_or("").to_owned();let path=split.next().unwrap_or("").to_owned();
    let mut headers=BTreeMap::new();
    loop{let mut line=String::new();match reader.read_line(&mut line){Ok(0)=>{record_event(&state,"headers_incomplete");return;},Ok(_)=>{},Err(_)=>{record_event(&state,"header_read_error");return;}}if line=="\r\n"{break;}let Some((k,v))=line.split_once(':')else{record_event(&state,"malformed_header");return;};headers.insert(k.to_ascii_lowercase(),v.trim().to_owned());}
    let size=headers.get("content-length").and_then(|s|s.parse::<usize>().ok()).unwrap_or(0);if size>MAX_COMPONENT{record_event(&state,"request_body_too_large");return;}
    let mut body=vec![0;size];if reader.read_exact(&mut body).is_err(){record_event(&state,"request_body_read_error");return;}
    let mut s=state.lock().unwrap();
    use base64::Engine as _;
    let auth=format!("Basic {}",base64::engine::general_purpose::STANDARD.encode(b"fixture:fixture-secret"));
    if headers.get("authorization")!=Some(&auth){s.wrong_auth=true;drop(s);record_status(&state,401);respond(reader.into_inner(),401,None,b"secret response must not leak",&state);return;}
    assert!(path.starts_with("/%E7%9B%AE%E5%BD%95%20%E7%99%BE%E5%88%86%25/"),"fixture request path did not match expected encoding");
    if let Some(code)=s.force_status{drop(s);record_status(&state,code);respond(reader.into_inner(),code,None,b"private-server-body fixture-secret",&state);return;}
    let mut barrier=None;
    let (code,data,tag)=if method=="GET" {
        let value=s.files.get(&path).cloned();
        let mut value=value;
        if path.ends_with(SYNC_NAME) && s.corrupt_sync_size {
            if let Some((bytes,_))=&mut value {
                let mut manifest:SyncManifest=serde_json::from_slice(bytes).unwrap();
                manifest.component.compressed_size+=1;
                *bytes=bundle::canonical(&manifest).unwrap();
            }
        }
        if path.ends_with(SYNC_NAME){s.sync_gets+=1;if s.sync_gets<=2{barrier=s.barrier.clone();}}
        match value{Some((bytes,tag))=>if headers.get("if-none-match")==Some(&tag){(304,Vec::new(),Some(tag))}else{(200,bytes,Some(tag))},None=>(404,Vec::new(),None)}
    }else if method=="PUT"{
        s.puts.push((path.clone(),body.len()));
        let existing=s.files.get(&path).map(|(_,tag)|tag.clone());
        let reject=!s.ignore_conditions && (headers.get("if-none-match").is_some_and(|v|v=="*" && existing.is_some()) || headers.get("if-match").is_some_and(|v|existing.as_ref()!=Some(v)));
        if reject{(412,Vec::new(),None)}else{s.seq+=1;let tag=format!("\"etag-{}\"",s.seq);s.files.insert(path.clone(),(body,tag.clone()));(if existing.is_some(){204}else{201},Vec::new(),Some(tag))}
    }else{(405,Vec::new(),None)};
    let missing=s.missing_etag;let weak=s.weak;drop(s);
    if let Some(barrier)=barrier{record_event(&state,"sync_get_barrier_wait");if let Err(_message)=barrier.wait(){record_event(&state,"sync_get_barrier_timeout");record_status(&state,500);respond(reader.into_inner(),500,None,b"fixture synchronization barrier timed out",&state);return;}record_event(&state,"sync_get_barrier_released");}
    let tag=tag.map(|tag|if weak{format!("W/{tag}")}else{tag});
    record_status(&state,code);
    respond(reader.into_inner(),code,if missing{None}else{tag.as_deref()},&data,&state);
}
fn record_event(state:&Arc<Mutex<State>>,event:&'static str){let mut s=state.lock().unwrap_or_else(|e|e.into_inner());if s.events.len()<128{s.events.push(event);}}
fn record_status(state:&Arc<Mutex<State>>,code:u16){let mut s=state.lock().unwrap_or_else(|e|e.into_inner());if s.events.len()<128{s.events.push(match code{200=>"response_200",201=>"response_201",204=>"response_204",304=>"response_304",404=>"response_404",401=>"response_401",412=>"response_412",500=>"response_500",_=>"response_other_status"});}}
fn respond(mut stream:TcpStream,code:u16,tag:Option<&str>,bytes:&[u8],state:&Arc<Mutex<State>>){
    let header=format!("HTTP/1.1 {code} fixture\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n",bytes.len(),tag.map(|t|format!("ETag: {t}\r\n")).unwrap_or_default());
    if stream.write_all(header.as_bytes()).and_then(|_|stream.write_all(bytes)).and_then(|_|stream.flush()).is_err(){record_event(state,"response_write_error");}
}
fn row(uid:u64,id:u64)->crate::ledger::Record {
    crate::ledger::Record{uid,room:42,kind:"red".into(),id,title:format!("跨设备{id}"),status:"win".into(),detail:"可压缩的测试内容".repeat(50),end:1,updated:1,info:Default::default()}
}
fn device(rows:Vec<crate::ledger::Record>)->Sandbox{
    let dir=Sandbox::new();let mut db=crate::database::open(&dir.0).unwrap();crate::database::save(&mut db,&rows).unwrap();dir
}
#[test]
fn webdav_sync_content_addressed_repeated_and_single_component_transfer(){
    let fixture=Fixture::new();
    let rows=(0..512).map(|id|{let mut r=row(7,id);r.detail=(0..64).map(|part|format!("{:x}",md5::compute(format!("{id}:{part}:incompressible-fixture")))).collect();r}).collect();
    let dir=device(rows);
    let first=prepare(&fixture.config,&dir.0).unwrap();assert_eq!(first.traffic.objects,1);assert!(first.traffic.manifest_written);
    assert!(first.traffic.uploaded>64*1024,"首传应包含实际的大对象压缩正文");
    crate::database::sync::apply(&dir.0,&first.data).unwrap();
    let count=fixture.object_puts();let before=fixture.body_bytes();
    let same=prepare(&fixture.config,&dir.0).unwrap();
    assert_eq!(same.traffic.objects,0);assert!(!same.traffic.manifest_written);assert_eq!(fixture.object_puts(),count);
    assert!(fixture.body_bytes()-before<1024,"重复同步只写小型条件探针");assert!(same.traffic.downloaded<4096,"相同hash复用本机内容");
    eprintln!("sync traffic first upload={} download={} object_puts={}; repeated upload={} download={} object_puts={}",first.traffic.uploaded,first.traffic.downloaded,first.traffic.objects,same.traffic.uploaded,same.traffic.downloaded,same.traffic.objects);
    let options=bundle::Options{records:true,medals:false,configuration:false,preferences:true};
    let loaded=bundle::capture(&dir.0,&options).unwrap();upload_bundle(&fixture.config,&loaded).unwrap();
    let before=fixture.object_puts();
    let mut prefs=crate::ui_layout::Preferences::default();prefs.sidebar_collapsed=true;prefs.save(&dir.0).unwrap();
    let changed=bundle::capture(&dir.0,&options).unwrap();let traffic=upload_bundle(&fixture.config,&changed).unwrap();
    assert_eq!(fixture.object_puts()-before,1,"仅偏好组件变动应只PUT该对象");assert_eq!(traffic.objects,1);
    assert!(traffic.downloaded<8192,"大记录组件的强ETag未变，应304省去下载正文");
    eprintln!("single preference change upload={} download={} object_puts={}",traffic.uploaded,traffic.downloaded,traffic.objects);
    assert!(!fixture.state.lock().unwrap().wrong_auth);
}
#[test]
fn webdav_sync_http_backup_roundtrip_keeps_compatibility_and_verifies_objects(){
    let fixture=Fixture::new();assert_eq!(fixture.config.endpoint().unwrap().scheme(),"http");
    let dir=device(vec![row(7,1)]);let options=bundle::Options{records:true,medals:false,configuration:false,preferences:false};
    let loaded=bundle::capture(&dir.0,&options).unwrap();upload_bundle(&fixture.config,&loaded).unwrap();assert_eq!(fixture.assert_backup_objects(),1);
    let name=format!("bili-backup-{}.json",bundle::hash(&bundle::canonical(&loaded.manifest).unwrap()).unwrap());
    let downloaded=download_bundle(&fixture.config,&name).unwrap();assert_eq!(bundle::canonical(&loaded.values).unwrap(),bundle::canonical(&downloaded.values).unwrap());
    assert!(!fixture.state.lock().unwrap().wrong_auth);
}
#[test]
fn webdav_sync_rejects_published_manifest_with_same_hash_but_wrong_size(){
    let fixture=Fixture::new();
    fixture.state.lock().unwrap().corrupt_sync_size=true;
    let dir=device(vec![row(7,1)]);
    let error=prepare(&fixture.config,&dir.0).unwrap_err();
    assert!(error.to_string().contains("组件元数据不一致"),"{error:#}");
    assert_eq!(fixture.state.lock().unwrap().sync_gets,2);
}
#[test]
fn webdav_sync_two_devices_real_412_interleaving_keeps_both_business_keys(){
    let fixture=Fixture::new();
    // 先创建协议探针；真正的清单GET通过屏障保证两个设备都观察首次404。
    run(async{Remote::new(&fixture.config)?.verify_conditions().await}).unwrap();
    {fixture.state.lock().unwrap().barrier=Some(Arc::new(GetBarrier::new()));}
    let a=device(vec![row(7,1)]);let b=device(vec![row(8,1)]);
    let config_a=fixture.config.clone();let path_a=a.0.clone();let config_b=fixture.config.clone();let path_b=b.0.clone();
    let one=thread::spawn(move||prepare(&config_a,&path_a));let two=thread::spawn(move||prepare(&config_b,&path_b));
    let pa=one.join().unwrap().unwrap();let pb=two.join().unwrap().unwrap();assert!(pa.traffic.retries>0 || pb.traffic.retries>0,"应真实触发412重读");
    let final_a=prepare(&fixture.config,&a.0).unwrap_or_else(|error|panic!("final sync for device A failed: {error:#}; {}",fixture.diagnostic()));assert_eq!(final_a.data.records.len(),2);
    crate::database::sync::apply(&a.0,&final_a.data).unwrap();let final_b=prepare(&fixture.config,&b.0).unwrap_or_else(|error|panic!("final sync for device B failed: {error:#}; {}",fixture.diagnostic()));crate::database::sync::apply(&b.0,&final_b.data).unwrap();
    for dir in [&a.0,&b.0]{let db=crate::database::read_only(dir).unwrap();assert_eq!(db.query_row("SELECT count(*) FROM lottery_records",[],|r|r.get::<_,usize>(0)).unwrap(),2);}
}
#[test]
fn webdav_sync_rejects_weak_missing_etag_condition_ignorance_and_http_errors_without_leaks(){
    let dir=device(vec![row(7,1)]);
    for condition in [0,1,2] {
        let fixture=Fixture::new();{let mut s=fixture.state.lock().unwrap();match condition{0=>s.weak=true,1=>s.missing_etag=true,_=>s.ignore_conditions=true}}
        let error=format!("{:#}",prepare(&fixture.config,&dir.0).unwrap_err());
        assert!(!error.contains("fixture-secret") && !error.contains("http://"));
    }
    for code in [301,401,403,500] {
        let fixture=Fixture::new();fixture.state.lock().unwrap().force_status=Some(code);
        let error=format!("{:#}",prepare(&fixture.config,&dir.0).unwrap_err());assert!(error.contains(&code.to_string()));assert!(!error.contains("private-server-body") && !error.contains("fixture-secret"));
    }
}
#[test]
fn webdav_sync_rejects_missing_corrupt_objects_bad_manifest_and_truncation_without_local_change(){
    for fault in [0,1,2,3] {
        let fixture=Fixture::new();let origin=device(vec![row(7,1)]);prepare(&fixture.config,&origin.0).unwrap();let other=device(Vec::new());
        {let mut s=fixture.state.lock().unwrap();let key=s.files.keys().find(|k|if fault==3{k.ends_with(SYNC_NAME)}else{k.contains("bili-object-")}).unwrap().clone();match fault{0=>{s.files.remove(&key);},1=>{s.files.get_mut(&key).unwrap().0=vec![1,2,3];},2=>{let obj=&mut s.files.get_mut(&key).unwrap().0;obj.truncate(obj.len()/2);},_=>{s.files.get_mut(&key).unwrap().0=b"{\"version\":999}".to_vec();}}}
        assert!(prepare(&fixture.config,&other.0).is_err());let db=crate::database::read_only(&other.0).unwrap();assert_eq!(db.query_row("SELECT count(*) FROM lottery_records",[],|r|r.get::<_,usize>(0)).unwrap(),0);
    }
}

#[test]
fn webdav_sync_client_rejects_non_loopback_http_before_network_access(){
    let config=Config{directory:"http://legacy.example.test/backups/".into(),username:"fixture".into(),password:"fixture-secret".into(),automatic:false};
    assert!(Remote::new(&config).is_err());
}
