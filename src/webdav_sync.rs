//! 内容寻址对象与条件发布清单。凭据仅发送给配置目录，禁止跳转及任意远端路径。
use anyhow::{ensure, Context, Result};
use crate::{backup_bundle::{self as bundle, Component, Loaded, Manifest, MAX_COMPONENT}, database::sync::Data, webdav::Config};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, time::Duration};

const SYNC_NAME:&str="bili-sync-v1.json";
const CAPABILITY:&str="bili-sync-condition-v1.json";
const MAX_MANIFEST:usize=64*1024;
fn verified_objects()->&'static std::sync::Mutex<BTreeMap<String,String>>{
    static CACHE:std::sync::OnceLock<std::sync::Mutex<BTreeMap<String,String>>>=std::sync::OnceLock::new();
    CACHE.get_or_init(||std::sync::Mutex::new(BTreeMap::new()))
}
#[derive(Clone,Debug,Default)]
pub(crate) struct Traffic { pub downloaded:usize,pub uploaded:usize,pub objects:usize,pub manifest_written:bool,pub retries:usize }
#[derive(Clone,Debug)]
pub(crate) struct Prepared { pub data:Data,pub traffic:Traffic }
#[derive(Clone,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncManifest { protocol:String,version:u32,component:Component }
impl SyncManifest {
    fn new(data:&Data)->Result<(Self,Vec<u8>)> {
        let plain=bundle::canonical(data)?;let compressed=bundle::compress(&plain)?;
        Ok((Self{protocol:"bili-sync".into(),version:1,component:Component::new("records",&plain,&compressed)?},compressed))
    }
    fn validate(&self)->Result<()> {
        ensure!(self.protocol=="bili-sync" && self.version==1 && self.component.kind=="records","未知同步清单协议");
        Manifest::new(vec![self.component.clone()]).validate()
    }
}
fn etag(headers:&reqwest::header::HeaderMap)->Result<String> {
    let value=headers.get(reqwest::header::ETAG).and_then(|h|h.to_str().ok()).context("WebDAV未提供强ETag，不能安全同步")?;
    ensure!(value.starts_with('"') && value.ends_with('"') && value.len()>=3 && value.len()<=256 && !value[1..value.len()-1].contains('"') && !value.chars().any(|c|c.is_control()),"WebDAV返回弱ETag或无效ETag，不能安全同步");Ok(value.into())
}
fn net(error:reqwest::Error)->anyhow::Error {
    anyhow::anyhow!(if error.is_timeout(){"WebDAV同步请求超时，未确认发布；重试会先读取当前清单"}else{"WebDAV同步网络失败，请检查连接和TLS证书"})
}
fn status(code:reqwest::StatusCode)->Result<()> {
    if code.is_success(){return Ok(());}
    let text=match code.as_u16(){301..=399=>"已拒绝重定向，避免凭据转发",401=>"认证失败",403=>"目录权限不足",404=>"远端对象缺失",405|501=>"服务器不支持所需方法",412=>"远端已被其他设备修改，可重试",413=>"服务器拒绝文件大小",429=>"服务器限流",500..=599=>"服务器内部错误",_=>"服务器拒绝本次操作"};
    anyhow::bail!("WebDAV HTTP {}：{text}",code.as_u16())
}
struct Remote<'a>{client:reqwest::Client,config:&'a Config,traffic:Traffic}
impl<'a> Remote<'a>{
    fn new(config:&'a Config)->Result<Self>{
        config.endpoint()?;
        let client=crate::webdav::client(config,Duration::from_secs(30)).map_err(|_|anyhow::anyhow!("无法创建WebDAV同步客户端"))?;
        Ok(Self{client,config,traffic:Traffic::default()})
    }
    fn request(&self,method:reqwest::Method,name:&str)->Result<reqwest::RequestBuilder>{
        let req=self.client.request(method,crate::webdav::remote_url(self.config,name)?);
        Ok(if self.config.username.is_empty(){req}else{req.basic_auth(&self.config.username,Some(&self.config.password))})
    }
    async fn get(&mut self,name:&str,limit:usize,missing:bool)->Result<Option<(Vec<u8>,String)>>{
        let mut response=self.request(reqwest::Method::GET,name)?.send().await.map_err(net)?;
        if response.status()==reqwest::StatusCode::NOT_FOUND && missing{return Ok(None);}
        status(response.status())?;ensure!(response.status()==reqwest::StatusCode::OK,"WebDAV GET未返回完整内容");
        let tag=etag(response.headers())?;
        ensure!(response.content_length().is_none_or(|n|n<=limit as u64),"WebDAV响应正文超限");
        let mut bytes=Vec::new();
        while let Some(chunk)=response.chunk().await.map_err(net)?{ensure!(bytes.len().saturating_add(chunk.len())<=limit,"WebDAV响应正文超限");bytes.extend_from_slice(&chunk);}
        self.traffic.downloaded+=bytes.len();Ok(Some((bytes,tag)))
    }
    async fn put(&mut self,name:&str,body:&[u8],condition:(&str,&str))->Result<(reqwest::StatusCode,Option<String>)>{
        ensure!(body.len()<=MAX_COMPONENT,"WebDAV同步对象超限");
        let response=self.request(reqwest::Method::PUT,name)?.header(condition.0,condition.1).header("Content-Type","application/octet-stream").body(body.to_vec()).send().await.map_err(net)?;
        self.traffic.uploaded+=body.len();
        let code=response.status();
        if code==reqwest::StatusCode::PRECONDITION_FAILED{return Ok((code,None));}
        status(code)?;ensure!(matches!(code.as_u16(),200|201|204),"WebDAV未明确确认写入");
        Ok((code,Some(etag(response.headers())?)))
    }
    /// 固定、无业务数据的小探针检验两种条件写。若服务器忽略条件，失败并保留探针，绝不无条件发布业务清单。
    async fn verify_conditions(&mut self)->Result<()> {
        const CONTENT:&[u8]=b"{\"protocol\":\"bili-conditional-write-probe\",\"version\":1}";
        let initial=self.get(CAPABILITY,1024,true).await?;
        if initial.is_none(){let _=self.put(CAPABILITY,CONTENT,("If-None-Match","*")).await?;}
        let (bytes,tag)=self.get(CAPABILITY,1024,false).await?.context("条件写探针缺失")?;
        ensure!(bytes==CONTENT,"WebDAV条件写探针已被其他内容占用");
        let (code,_)=self.put(CAPABILITY,CONTENT,("If-None-Match","*")).await?;
        ensure!(code==reqwest::StatusCode::PRECONDITION_FAILED,"服务器忽略If-None-Match，已停止同步");
        let wrong=if tag=="\"bili-invalid-condition-1\""{"\"bili-invalid-condition-2\""}else{"\"bili-invalid-condition-1\""};
        let (code,_)=self.put(CAPABILITY,CONTENT,("If-Match",wrong)).await?;
        ensure!(code==reqwest::StatusCode::PRECONDITION_FAILED,"服务器忽略If-Match，已停止同步");Ok(())
    }
    async fn object(&mut self,component:&Component)->Result<Vec<u8>>{
        ensure!(bundle::valid_hash(&component.hash),"同步对象身份无效");
        let name=format!("bili-object-{}.json.gz",component.hash);
        let (bytes,_)=self.get(&name,component.compressed_size.min(MAX_COMPONENT),false).await?.context("同步对象缺失")?;
        component.verify(&bytes)
    }
    async fn upload_object(&mut self,component:&Component,compressed:&[u8])->Result<()> {
        component.verify(compressed)?;
        let name=format!("bili-object-{}.json.gz",component.hash);
        // 已验证过的强ETag允许条件GET返回304，组件未变时连下载正文也省去。
        // 缓存只在本进程生效；重启后首次重新有界读取校验，不把未验证对象当成功。
        let cache_key=bundle::hash(&bundle::canonical(&(self.config.endpoint()?.as_str(),&component.hash))?)?;
        let cached=verified_objects().lock().unwrap().get(&cache_key).cloned();
        let mut request=self.request(reqwest::Method::GET,&name)?;
        if let Some(tag)=&cached{request=request.header("If-None-Match",tag);}
        let mut response=request.send().await.map_err(net)?;
        if response.status()==reqwest::StatusCode::NOT_MODIFIED {
            ensure!(cached.as_deref()==Some(etag(response.headers())?.as_str()),"WebDAV对象304的强ETag不一致");return Ok(());
        }
        if response.status()!=reqwest::StatusCode::NOT_FOUND {
            status(response.status())?;ensure!(response.status()==reqwest::StatusCode::OK,"WebDAV对象GET未返回完整内容");
            let tag=etag(response.headers())?;let mut bytes=Vec::new();
            ensure!(response.content_length().is_none_or(|n|n<=component.compressed_size as u64),"WebDAV对象超限");
            while let Some(chunk)=response.chunk().await.map_err(net)?{ensure!(bytes.len().saturating_add(chunk.len())<=component.compressed_size,"WebDAV对象超限");bytes.extend_from_slice(&chunk);}
            self.traffic.downloaded+=bytes.len();component.verify(&bytes)?;
            let mut cache=verified_objects().lock().unwrap();if cache.len()>=4096{cache.clear();}cache.insert(cache_key,tag);return Ok(());
        }
        let (code,_)=self.put(&name,compressed,("If-None-Match","*")).await?;
        if code!=reqwest::StatusCode::PRECONDITION_FAILED{self.traffic.objects+=1;}
        let (stored,tag)=self.get(&name,component.compressed_size.min(MAX_COMPONENT),false).await?.context("上传对象未能读回")?;
        component.verify(&stored)?;let mut cache=verified_objects().lock().unwrap();if cache.len()>=4096{cache.clear();}cache.insert(cache_key,tag);Ok(())
    }
    async fn sync_data(&mut self,local:&Data)->Result<Data>{
        self.verify_conditions().await?;
        let mut accumulated=local.union(&Data::default())?;
        for attempt in 0..3 {
            self.traffic.retries=attempt;
            let remote=self.get(SYNC_NAME,MAX_MANIFEST,true).await?;
            let mut current_tag=None;let mut current_hash=None;
            if let Some((bytes,tag))=remote {
                let manifest:SyncManifest=serde_json::from_slice(&bytes).map_err(|_|anyhow::anyhow!("远端同步清单JSON无效"))?;
                manifest.validate()?;
                let local_bytes=bundle::canonical(&accumulated)?;
                // 同哈希只证明清单相同，不能证明对象仍在。强 ETag 可复用；缺失时条件补传并读回。
                if bundle::hash(&local_bytes)?==manifest.component.hash {
                    accumulated.validate_for_publish()?;
                    self.upload_object(&manifest.component,&bundle::compress(&local_bytes)?).await?;
                    return Ok(accumulated);
                }
                let bytes=self.object(&manifest.component).await?;
                let data:Data=serde_json::from_slice(&bytes).map_err(|_|anyhow::anyhow!("远端同步记录格式无效"))?;
                data.validate()?;accumulated=accumulated.union(&data)?;
                current_tag=Some(tag);current_hash=Some(manifest.component.hash);
            }
            // 每轮 412 后重新检查合并结果，再上传对象和条件发布清单。
            accumulated.validate_for_publish()?;
            let (manifest,compressed)=SyncManifest::new(&accumulated)?;
            if current_hash.as_deref()==Some(&manifest.component.hash){return Ok(accumulated);}
            self.upload_object(&manifest.component,&compressed).await?;
            let bytes=bundle::canonical(&manifest)?;
            ensure!(bytes.len()<=MAX_MANIFEST,"远端清单超限");
            let condition=if let Some(tag)=current_tag.as_deref(){("If-Match",tag)}else{("If-None-Match","*")};
            let (code,_)=self.put(SYNC_NAME,&bytes,condition).await?;
            if code==reqwest::StatusCode::PRECONDITION_FAILED{continue;}
            self.traffic.manifest_written=true;
            // 必须读回确认服务端已发布本次内容，联网成功不等于同步成功。
            let (published,_)=self.get(SYNC_NAME,MAX_MANIFEST,false).await?.context("同步清单发布后缺失")?;
            let check:SyncManifest=serde_json::from_slice(&published).map_err(|_|anyhow::anyhow!("发布后同步清单无效"))?;
            check.validate()?;
            if check.component.hash==manifest.component.hash {
                ensure!(check.component==manifest.component,"发布后同步清单的组件元数据不一致");
                return Ok(accumulated);
            }
            // 正常的后续并发写可能已经包含另一设备数据，下一轮重读并合并。
        }
        anyhow::bail!("三次条件发布均遇到并发修改；远端未被无条件覆盖，请稍后重试")
    }
}
fn run<T>(future:impl std::future::Future<Output=Result<T>>)->Result<T>{
    tokio::runtime::Builder::new_current_thread().enable_all().build().context("无法启动同步后台服务")?.block_on(async{tokio::time::timeout(Duration::from_secs(120),future).await.map_err(|_|anyhow::anyhow!("WebDAV同步总耗时超过120秒，重试会先读取远端清单"))?})
}
/// 只下载/合并/发布协议数据，尚未改本机业务库；UI后续必须进入维护门禁再apply。
pub(crate) fn prepare(config:&Config,dir:&Path)->Result<Prepared>{
    let db=crate::database::read_only(dir)?;let tx=db.unchecked_transaction()?;
    let local=crate::database::sync::export(&tx)?;drop(tx);drop(db);
    run(async{let mut remote=Remote::new(config)?;let data=remote.sync_data(&local).await?;Ok(Prepared{data,traffic:remote.traffic})})
}
pub(crate) fn upload_bundle(config:&Config,loaded:&Loaded)->Result<Traffic>{
    loaded.validate()?;
    run(async{
        let mut remote=Remote::new(config)?;remote.verify_conditions().await?;
        for c in &loaded.manifest.components {
            let bytes=bundle::compress(&bundle::canonical(&loaded.values[&c.kind])?)?;
            remote.upload_object(c,&bytes).await?;
        }
        let bytes=bundle::canonical(&loaded.manifest)?;
        let name=format!("bili-backup-{}.json",bundle::hash(&bytes)?);
        match remote.get(&name,MAX_MANIFEST,true).await? {
            Some((current,_))=>ensure!(current==bytes,"同名备份清单内容不一致"),
            None=>{let _=remote.put(&name,&bytes,("If-None-Match","*")).await?;
                let (stored,_)=remote.get(&name,MAX_MANIFEST,false).await?.context("备份清单发布后缺失")?;ensure!(stored==bytes,"备份清单未正确发布");remote.traffic.manifest_written=true;}
        }
        Ok(remote.traffic)
    })
}
/// 只接受本协议规范清单文件名，不能把清单中的任意URL作为下载目标。
pub(crate) fn download_bundle(config:&Config,name:&str)->Result<Loaded>{
    let h=name.strip_prefix("bili-backup-").and_then(|s|s.strip_suffix(".json")).context("请输入本程序生成的WebDAV备份清单文件名")?;
    ensure!(bundle::valid_hash(h),"远端备份清单文件名无效");
    run(async{
        let mut remote=Remote::new(config)?;
        let (bytes,_)=remote.get(name,MAX_MANIFEST,false).await?.context("远端备份清单缺失")?;
        ensure!(bundle::hash(&bytes)?==h,"远端备份清单hash不符");
        let manifest:Manifest=serde_json::from_slice(&bytes).map_err(|_|anyhow::anyhow!("远端备份清单无效"))?;
        manifest.validate()?;
        let mut values=BTreeMap::new();
        for c in &manifest.components {
            let bytes=remote.object(c).await?;
            let value=serde_json::from_slice(&bytes).map_err(|_|anyhow::anyhow!("远端备份组件JSON无效"))?;values.insert(c.kind.clone(),value);
        }
        let loaded=Loaded{manifest,values};loaded.validate()?;Ok(loaded)
    })
}

#[cfg(test)]
#[path="webdav_sync_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn webdav_sync_same_hash_repairs_missing_object_and_rejects_changed_corrupt_bytes() -> Result<()> {
        let fixture = tests::Fixture::new();
        run(async {
            let mut remote = Remote::new(&fixture.config)?;
            let local = Data::default();
            let (manifest, mut compressed) = SyncManifest::new(&local)?;
            let name = format!("bili-object-{}.json.gz", manifest.component.hash);
            let (_, original_tag) = remote.put(SYNC_NAME, &bundle::canonical(&manifest)?, ("If-None-Match", "*")).await?;
            // 清单与本机相同，但对象不存在。补传后再同步应收到 304，不再上传。
            remote.sync_data(&local).await?;
            assert_eq!(remote.traffic.objects, 1);
            let (stored, tag) = remote.get(&name, MAX_COMPONENT, false).await?.unwrap();
            assert_eq!(stored, compressed);
            remote.sync_data(&local).await?;
            assert_eq!(remote.traffic.objects, 1);
            assert!(!remote.traffic.manifest_written);
            compressed[0] ^= 1;
            let (status, _) = remote.put(&name, &compressed, ("If-Match", &tag)).await?;
            assert!(status.is_success());
            assert!(remote.sync_data(&local).await.is_err());
            assert_eq!(remote.get(&name, MAX_COMPONENT, false).await?.unwrap().0, compressed);
            assert_eq!(remote.get(SYNC_NAME, MAX_MANIFEST, false).await?.unwrap().1, original_tag.unwrap());
            Ok(())
        })
    }

    #[test]
    fn webdav_sync_rejects_unapplicable_union_before_object_or_manifest_write() -> Result<()> {
        let fixture = tests::Fixture::new();
        let versions = |range: std::ops::Range<u64>| Data {
            records: range.map(|updated| crate::record::Record {
                uid: 1, room: 2, kind: "red".into(), id: 3, title: "奖品".into(),
                status: "win".into(), detail: String::new(), end: 1, updated, info: Default::default(),
            }).collect(),
            ..Default::default()
        };
        run(async {
            let mut origin = Remote::new(&fixture.config)?;
            origin.sync_data(&versions(0..64)).await?;
            let before = origin.get(SYNC_NAME, MAX_MANIFEST, false).await?;
            let mut other = Remote::new(&fixture.config)?;
            let error = other.sync_data(&versions(64..65)).await.unwrap_err();
            assert!(error.to_string().contains("超过64"), "{error:#}");
            assert_eq!(other.traffic.objects, 0);
            assert!(!other.traffic.manifest_written);
            assert_eq!(origin.get(SYNC_NAME, MAX_MANIFEST, false).await?, before);
            Ok(())
        })
    }
}
