//! 可移植的可选备份。只接受固定组件，不遍历数据目录，不包含凭据或执行意图。
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fs, io::{Read, Write}, path::{Path, PathBuf}};
use base64::Engine as _;

pub(crate) const MAX_COMPONENT: usize = 32 * 1024 * 1024;
pub(crate) const MAX_PACKAGE: usize = 96 * 1024 * 1024;
pub(crate) const MAX_ROWS: usize = 100_000;
const FORMAT: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Options {
    pub records: bool,
    pub medals: bool,
    pub configuration: bool,
    pub preferences: bool,
}
impl Default for Options {
    fn default() -> Self { Self { records: true, medals: true, configuration: false, preferences: false } }
}
impl Options {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.records || self.medals || self.configuration || self.preferences, "请至少选择一项备份内容"); Ok(())
    }
    pub fn load(dir: &Path) -> Result<Self> {
        let Some(bytes) = crate::store::read_limited(&dir.join("backup-options.json"), 4096)? else { return Ok(Self::default()); };
        let value: Self = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("备份内容设置无效，原文件已保留"))?;
        value.validate()?; Ok(value)
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        self.validate()?; fs::create_dir_all(dir)?;
        crate::store::atomic_write(&dir.join("backup-options.json"), &serde_json::to_vec(self)?)
    }
}

/// 使用 Windows CNG 单次 SHA-256，固定32字节输出，不添加依赖。
pub(crate) fn hash(bytes: &[u8]) -> Result<String> {
    use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    ensure!(bytes.len() <= MAX_PACKAGE, "待校验数据超出容量限制");
    let mut output = [0u8; 32];
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, bytes.as_ptr(), bytes.len().try_into()?, output.as_mut_ptr(), 32) };
    ensure!(status >= 0, "Windows SHA-256 校验失败");
    Ok(output.iter().map(|b| format!("{b:02x}")).collect())
}
pub(crate) fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// JSON 对象递归按键排序；数组顺序由各组件的业务键排序决定。
pub(crate) fn canonical<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut json = serde_json::to_value(value)?;
    // 默认有序映射无需再建树；启用 preserve_order 时原位递归排序。
    json.sort_all_objects();
    let bytes = serde_json::to_vec(&json)?;
    ensure!(bytes.len() <= MAX_COMPONENT, "单个备份组件超过32 MiB限制"); Ok(bytes)
}
pub(crate) fn compress(bytes: &[u8]) -> Result<Vec<u8>> {
    ensure!(bytes.len() <= MAX_COMPONENT, "组件过大");
    let mut writer = flate2::GzBuilder::new().mtime(0).write(Vec::new(), flate2::Compression::default());
    writer.write_all(bytes)?; Ok(writer.finish()?)
}
pub(crate) fn expand(bytes: &[u8], size: usize) -> Result<Vec<u8>> {
    ensure!(size <= MAX_COMPONENT && bytes.len() <= MAX_COMPONENT, "备份压缩组件超限");
    let mut plain = Vec::new();
    flate2::read::MultiGzDecoder::new(bytes).take(size as u64 + 1).read_to_end(&mut plain).context("备份 gzip 数据损坏")?;
    ensure!(plain.len() == size, "备份解压大小不匹配或超限"); Ok(plain)
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Component {
    pub kind: String,
    pub format: u32,
    pub hash: String,
    pub size: usize,
    pub compressed_size: usize,
    pub encoding: String,
}
impl Component {
    pub fn new(kind: &str, plain: &[u8], compressed: &[u8]) -> Result<Self> {
        ensure!(matches!(kind, "records" | "medals" | "configuration" | "preferences"), "不支持的备份组件");
        Ok(Self { kind: kind.into(), format: FORMAT, hash: hash(plain)?, size: plain.len(), compressed_size: compressed.len(), encoding: "gzip".into() })
    }
    pub fn verify(&self, compressed: &[u8]) -> Result<Vec<u8>> {
        ensure!(self.format == FORMAT && self.encoding == "gzip" && valid_hash(&self.hash), "未知组件格式或校验值");
        ensure!(compressed.len() == self.compressed_size, "备份对象大小不匹配");
        let plain = expand(compressed, self.size)?;
        ensure!(hash(&plain)? == self.hash, "备份对象SHA-256不匹配"); Ok(plain)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest { pub protocol: String, pub version: u32, pub components: Vec<Component> }
impl Manifest {
    pub fn new(components: Vec<Component>) -> Self { Self { protocol: "bili-backup".into(), version: FORMAT, components } }
    pub fn validate(&self) -> Result<()> {
        ensure!(self.protocol == "bili-backup" && self.version == FORMAT, "未知备份协议，不能应用");
        ensure!(!self.components.is_empty() && self.components.len() <= 4, "备份组件数量无效");
        let mut kinds = std::collections::BTreeSet::new();
        let mut total = 0usize;
        for c in &self.components {
            ensure!(matches!(c.kind.as_str(), "records"|"medals"|"configuration"|"preferences") && kinds.insert(&c.kind), "备份组件未知或重复");
            ensure!(c.size <= MAX_COMPONENT && c.compressed_size <= MAX_COMPONENT && c.format == FORMAT && c.encoding == "gzip" && valid_hash(&c.hash), "组件格式或大小无效");
            total = total.checked_add(c.size).context("备份总量溢出")?;
        }
        ensure!(total <= MAX_PACKAGE, "备份内容总量超过96 MiB限制"); Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package { manifest: Manifest, objects: BTreeMap<String, String> }
#[derive(Clone)]
pub(crate) struct Loaded { pub manifest: Manifest, pub values: BTreeMap<String, Value> }
impl Loaded {
    pub fn validate(&self) -> Result<()> {
        self.manifest.validate()?;
        ensure!(self.values.len() == self.manifest.components.len(), "备份组件缺失");
        for c in &self.manifest.components {
            let v = self.values.get(&c.kind).context("备份组件缺失")?;
            ensure!(hash(&canonical(v)?)? == c.hash, "备份预览后内容已变化");
            match c.kind.as_str() {
                "records" => { let data = crate::database::sync::Data::deserialize(v).map_err(|_| anyhow::anyhow!("记录组件格式无效"))?; data.validate()?; }
                "medals" => { crate::database::sync::validate_medals(v)?; }
                "configuration" => { safe_config(v)?; }
                "preferences" => { let _: crate::ui_layout::Preferences = serde_json::from_value(v.clone()).map_err(|_| anyhow::anyhow!("界面偏好格式无效"))?; }
                _ => anyhow::bail!("未知组件"),
            }
        }
        Ok(())
    }
}
pub(crate) fn safe_config(value: &Value) -> Result<crate::model::Config> {
    let mut config: crate::model::Config = serde_json::from_value(value.clone()).map_err(|_| anyhow::anyhow!("配置组件无效"))?;
    config.auto_start_monitor = false; config.start_with_windows = false; config.start_to_tray = false;
    config.auto_anchor = false; config.auto_red = false; config.auto_follow = false; config.auto_unfollow = false;
    // 导入的数据包不能持久化一个稍后会被执行的程序路径；恢复后使用系统浏览器，用户需自行重新选择播放器。
    config.room_open_mode = "browser".into(); config.room_open_program.clear();
    config.validate().map_err(|_| anyhow::anyhow!("配置组件未通过校验"))?; Ok(config)
}
pub(crate) fn capture(dir: &Path, options: &Options) -> Result<Loaded> {
    options.validate()?;
    let db = crate::database::read_only(dir)?;
    let tx = db.unchecked_transaction()?;
    let mut values: BTreeMap<String, Value> = BTreeMap::new();
    if options.records { values.insert("records".into(), serde_json::to_value(crate::database::sync::export(&tx)?)?); }
    if options.medals { values.insert("medals".into(), crate::database::sync::export_medals(&tx)?); }
    if options.configuration {
        let bytes = crate::store::read_limited(&dir.join("config.json"), 2*1024*1024)?;
        let mut config: crate::model::Config = match bytes { Some(b) => serde_json::from_slice(&b).map_err(|_| anyhow::anyhow!("本地配置无效"))?, None => Default::default() };
        config.validate()?;
        // 只序列化已知普通配置字段，未知JSON键中的凭据不能随导出泄漏。
        values.insert("configuration".into(), serde_json::to_value(config)?);
    }
    if options.preferences {
        // 系统热键只属于当前机器，不经备份包或 WebDAV 传播。
        let mut value = serde_json::to_value(crate::ui_layout::Preferences::load(dir)?)?;
        if let Some(fields) = value.as_object_mut() { fields.remove("desktop_hotkeys"); }
        values.insert("preferences".into(), value);
    }
    let mut components = Vec::new();
    for (kind, value) in &values { let plain = canonical(value)?; components.push(Component::new(kind, &plain, &compress(&plain)?)?); }
    let loaded = Loaded { manifest: Manifest::new(components), values }; loaded.validate()?; Ok(loaded)
}
pub(crate) fn write(dir: &Path, loaded: &Loaded) -> Result<PathBuf> {
    loaded.validate()?;
    let mut objects = BTreeMap::new();
    for c in &loaded.manifest.components {
        let bytes = compress(&canonical(&loaded.values[&c.kind])?)?;
        objects.insert(c.hash.clone(), base64::engine::general_purpose::STANDARD.encode(bytes));
    }
    let bytes = serde_json::to_vec(&Package { manifest: loaded.manifest.clone(), objects })?;
    ensure!(bytes.len() <= MAX_PACKAGE, "备份包超过96 MiB限制");
    let directory = dir.join("backups"); fs::create_dir_all(&directory)?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let path = directory.join(format!("bundle-{nanos}-{}.blb", std::process::id()));
    ensure!(!crate::database::backups::exists(&path)?, "备份包命名冲突"); crate::store::atomic_write(&path, &bytes)?; Ok(path)
}
pub(crate) fn read(path: &Path) -> Result<Loaded> {
    let bytes = crate::store::read_limited(path, MAX_PACKAGE)?.context("备份包不存在")?;
    let package: Package = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("备份包格式无效"))?;
    drop(bytes);
    package.manifest.validate()?;
    ensure!(package.objects.len() == package.manifest.components.len(), "备份对象数量不匹配");
    let mut values = BTreeMap::new();
    for c in &package.manifest.components {
        let encoded = package.objects.get(&c.hash).context("备份对象缺失")?;
        ensure!(encoded.len() <= (MAX_COMPONENT + 2)/3*4 + 4, "备份对象超限");
        let compressed = base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|_| anyhow::anyhow!("备份对象编码无效"))?;
        let plain = c.verify(&compressed)?;
        drop(compressed);
        let value = serde_json::from_slice(&plain).map_err(|_| anyhow::anyhow!("备份组件JSON无效"))?;
        values.insert(c.kind.clone(), value);
    }
    drop(package.objects);
    let loaded = Loaded { manifest: package.manifest, values }; loaded.validate()?; Ok(loaded)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recovery { version: u32, rollback: String, originals: BTreeMap<String, Option<String>> }
const JOURNAL: &str = "bundle-recovery.json";

pub(crate) fn ensure_no_pending(dir: &Path) -> Result<()> {
    let pending = crate::database::backups::exists(&dir.join(JOURNAL)).context("无法检查整包恢复记录")?;
    ensure!(!pending, "尚有未完成恢复，需重启先回滚");
    Ok(())
}

// 日志意外丢失时，仅靠事后检查文件不存在不能证明提交或回滚成功。
#[derive(Debug)]
pub(crate) struct UnconfirmedRecovery(String);
impl std::fmt::Display for UnconfirmedRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
fn rollback_error(error: anyhow::Error, outcome: Result<bool>, rollback: &Path) -> anyhow::Error {
    let reason = match outcome {
        Ok(true) => return error.context("整包提交失败，数据库及普通配置已回滚；监控保持暂停"),
        Ok(false) => "恢复记录缺失，无法确认回滚，请先人工核对数据目录".to_string(),
        Err(recovery) => format!("自动回滚失败：{recovery:#}；请保留恢复记录并重启重试"),
    };
    error.context(UnconfirmedRecovery(format!(
        "整包提交中断，{reason}；禁止继续写入数据目录。完整回滚副本：{}", rollback.display()
    )))
}

#[cfg(test)]
pub(crate) static FAIL_FILE_COMMIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// 跨文件恢复采用写前日志：journal存在代表整包未确认，启动必须先回滚数据库和两个普通文件。
/// journal在所有提交完成后才移除。UI重载失败时数据已经提交，界面应提示保持暂停并重启。
pub(crate) fn recover_pending(dir: &Path) -> Result<bool> {
    let journal = dir.join(JOURNAL);
    let Some(bytes) = crate::store::read_limited(&journal, 8*1024*1024)? else {
        ensure_no_pending(dir)?;
        return Ok(false);
    };
    let pending: Recovery = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("备份恢复记录损坏，请勿继续写入数据目录"))?;
    ensure!(pending.version == FORMAT && pending.originals.keys().all(|k| matches!(k.as_str(), "config.json"|"ui-preferences.json")), "未知跨文件恢复记录");
    let preview = crate::database::backups::restore_preview(dir, &pending.rollback)?;
    crate::database::backups::restore_apply(dir, &pending.rollback, &preview)?;
    for (name, original) in pending.originals {
        let target = dir.join(name);
        if let Some(encoded) = original {
            let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|_| anyhow::anyhow!("恢复记录编码无效"))?;
            ensure!(bytes.len() <= 2*1024*1024, "恢复配置超限"); crate::store::atomic_write(&target, &bytes)?;
        } else if let Err(error) = fs::remove_file(&target) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(error).with_context(|| format!("回滚时无法清除新建的 {}", target.display()));
            }
        }
    }
    fs::remove_file(journal)?; Ok(true)
}
pub(crate) fn apply(dir: &Path, loaded: &Loaded) -> Result<crate::database::sync::Summary> {
    loaded.validate()?;
    ensure_no_pending(dir)?;
    let rollback = crate::database::backup(dir)?;
    let mut originals = BTreeMap::new(); let mut files = BTreeMap::new();
    if let Some(config) = loaded.values.get("configuration") {
        files.insert("config.json".to_string(), serde_json::to_vec_pretty(&safe_config(config)?)?);
    }
    if let Some(preferences) = loaded.values.get("preferences") {
        let mut p: crate::ui_layout::Preferences = serde_json::from_value(preferences.clone())?;
        p.desktop_hotkeys = crate::ui_layout::Preferences::load(dir)?.desktop_hotkeys;
        files.insert("ui-preferences.json".to_string(), serde_json::to_vec_pretty(&p)?);
    }
    for name in files.keys() { originals.insert(name.clone(), crate::store::read_limited(&dir.join(name), 2*1024*1024)?.map(|b| base64::engine::general_purpose::STANDARD.encode(b))); }
    let journal = Recovery { version: FORMAT, rollback: rollback.file_name().context("回滚副本无文件名")?.to_string_lossy().into_owned(), originals };
    crate::store::atomic_write(&dir.join(JOURNAL), &serde_json::to_vec(&journal)?)?;
    let result: Result<crate::database::sync::Summary> = (|| {
        let records = loaded.values.get("records").map(crate::database::sync::Data::deserialize).transpose()?;
        let summary = crate::database::sync::apply_components(dir, records.as_ref(), loaded.values.get("medals"))?;
        for (index,(name, bytes)) in files.into_iter().enumerate() {
            #[cfg(test)]
            ensure!(FAIL_FILE_COMMIT.load(std::sync::atomic::Ordering::Relaxed) != index+1, "测试注入：普通配置提交失败");
            #[cfg(not(test))] let _=index;
            crate::store::atomic_write(&dir.join(name), &bytes)?;
        }
        fs::remove_file(dir.join(JOURNAL))?;
        Ok(crate::database::sync::Summary{rollback:Some(rollback.clone()),..summary})
    })();
    result.map_err(|error| rollback_error(error, recover_pending(dir), &rollback))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_distinguishes_missing_journal_failed_check_and_completed_rollback() -> Result<()> {
        let dir = crate::webdav::tests::Sandbox::new();
        let rollback = dir.0.join("data-123.db");
        let failure = |outcome| rollback_error(anyhow::anyhow!("提交错误"), outcome, &rollback);
        let missing = failure(recover_pending(&dir.0));
        assert!(missing.is::<UnconfirmedRecovery>());
        assert!(format!("{missing:#}").contains("恢复记录缺失"));
        assert!(!format!("{missing:#}").contains("已回滚"));
        let failed = failure(Err(anyhow::anyhow!("读取错误")));
        let message = format!("{failed:#}");
        assert!(failed.is::<UnconfirmedRecovery>());
        assert!(message.contains("提交错误") && message.contains("读取错误") && message.contains("data-123.db"));
        let completed = failure(Ok(true));
        assert!(!completed.is::<UnconfirmedRecovery>() && completed.to_string().contains("已回滚"));
        assert!(ensure_no_pending(Path::new("invalid\0dir")).is_err());
        fs::write(dir.0.join(JOURNAL), b"invalid")?;
        assert!(ensure_no_pending(&dir.0).is_err());
        assert!(recover_pending(&dir.0).is_err());
        assert_eq!(fs::read(dir.0.join(JOURNAL))?, b"invalid");
        Ok(())
    }
}
