//! 本地配置、账号凭据及旧脚本配置导入。
//!
//! 配置使用 JSON，Cookie 使用当前 Windows 用户的 DPAPI 加密。
//! 读取错误必须保留，只有文件不存在才能当作尚未初始化的数据。
use crate::model::Config;
use anyhow::{Context, Result};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

// 仅在入口持有默认目录及目标目录的独占锁后设置一次；后台读写不会在运行期间换库。
static ACTIVE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn dir() -> PathBuf {
    ACTIVE.get().cloned().unwrap_or_else(default_dir)
}

pub(crate) fn select_dir(path: PathBuf) -> Result<()> {
    ACTIVE.set(path).map_err(|_| anyhow::anyhow!("本次运行已选定数据目录"))
}

/// 默认位置始终保留单实例锁和位置记录；环境变量缺失时回退到当前目录。
pub(crate) fn default_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("BiliLotteryRust")
}
pub fn load() -> Result<Config> {
    load_from(dir().join("config.json"))
}
/// 只将文件不存在返回为 None；拒绝锁定、无权限和其他读取失败。
/// 同时检查元数据和实际读取长度，防止文件在检查后增长而绕过容量限制。
pub(crate) fn read_limited(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context(format!("打开数据文件失败：{}", path.display())),
    };
    anyhow::ensure!(
        file.metadata()?.len() <= limit as u64,
        "数据文件超过{}字节限制：{}",
        limit,
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .context(format!("读取数据文件失败：{}", path.display()))?;
    anyhow::ensure!(
        bytes.len() <= limit,
        "数据文件超过{}字节限制：{}",
        limit,
        path.display()
    );
    Ok(Some(bytes))
}
pub(crate) fn load_from(path: PathBuf) -> Result<Config> {
    let Some(data) = read_limited(&path, 2 * 1024 * 1024)? else {
        return Ok(Config::default());
    };
    // 反序列化错误可能包含原始字段值；不要把文件内容带入界面日志。
    let mut c = serde_json::from_slice::<serde_json::Value>(&data)
        .and_then(native_config)
        .map_err(|_| anyhow::anyhow!("配置文件格式无效"))
        .context(format!(
            "解析配置文件失败，请先备份后修复：{}",
            path.display()
        ))?;
    c.validate()
        .context(format!("校验配置文件失败：{}", path.display()))?;
    Ok(c)
}
pub fn save(config: &Config) -> Result<()> {
    save_to(config, dir())
}
// 导出直接序列化传入的配置，不轮换本地配置备份，也不包含单独保存的账号凭据。
pub(crate) fn export_config(config: &Config, directory: &Path) -> Result<PathBuf> {
    let data = serde_json::to_vec_pretty(config)?;
    fs::create_dir_all(directory)?;
    let stamp = crate::model::local_time().replace(['-', ':', ' '], "");
    write_then_publish(&directory.join("export-config.json"), &data, |temp| {
        for i in 0..10_000 {
            let path = directory.join(match i {
                0 => "export-config.json".to_owned(),
                1 => format!("export-config-{stamp}.json"),
                _ => format!("export-config-{stamp}-{i}.json"),
            });
            if path.try_exists()? {
                continue;
            }
            match crate::database::backups::rename_new(temp, &path) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "导出文件重名过多，请稍后重试",
        ))
    })
}

/// 编辑区可以包含尚未写完的 JSON；只保存 UTF-8 原文，不经过 Config 转换。
pub(crate) fn save_json_copy(mut path: PathBuf, text: &str) -> Result<PathBuf> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        path.as_mut_os_string().push(".json");
    }
    // 即使首次启动尚未生成 config.json，也不能借另存为绕过配置校验。
    let parent = path
        .parent()
        .context("请选择保存目录")?
        .canonicalize()
        .context("无法访问保存目录")?;
    for data in [dir(), default_dir()] {
        anyhow::ensure!(
            !data.try_exists()? || !parent.starts_with(data.canonicalize()?),
            "请将 JSON 副本保存在应用数据目录之外"
        );
    }
    anyhow::ensure!(!path.try_exists()?, "文件已存在，请换一个文件名");
    write_then_publish(&path, text.as_bytes(), |temp| {
        crate::database::backups::rename_new(temp, &path)
    })?;
    Ok(path)
}

fn save_to(config: &Config, directory: PathBuf) -> Result<()> {
    // 校验副本以免修改调用方草稿；旧文件备份成功后才写临时文件并替换目标。
    let path = directory.join("config.json");
    let mut c = config.clone();
    c.validate()
        .context(format!("保存前校验配置失败：{}", path.display()))?;
    fs::create_dir_all(&directory).context(format!("创建配置目录失败：{}", directory.display()))?;
    let backup = directory.join("config.backup.json");
    match fs::metadata(&path) {
        Ok(_) => {
            fs::copy(&path, &backup).context(format!(
                "备份配置文件失败：{} -> {}",
                path.display(),
                backup.display()
            ))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).context(format!("备份前读取配置文件属性失败：{}", path.display()))
        }
    }
    let data = serde_json::to_vec_pretty(&c)
        .context(format!("序列化待保存配置失败：{}", path.display()))?;
    atomic_write(&path, &data)
}

/// 在目标目录独占创建临时文件，写完并同步到磁盘后关闭句柄，再通过重命名提交。
/// 临时文件重名时拒绝覆盖。目标文件可以被替换，提交失败时只尝试清理本次创建的临时文件。
pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    write_then_publish(path, data, |temp| fs::rename(temp, path))
}
fn write_then_publish<T>(
    path: &Path,
    data: &[u8],
    publish: impl FnOnce(&Path) -> std::io::Result<T>,
) -> Result<T> {
    use std::{
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .context(format!("创建数据临时文件失败：{}", temp.display()))?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        publish(&temp)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.with_context(|| format!("原数据未提交，保存失败：{}", path.display()))
}
/// DPAPI 不弹出交互窗口；复制返回内容后用 LocalFree 释放系统分配的内存。
/// 凭据与 Windows 用户绑定，不能视为跨账号或跨机器的可移植密文。
pub(crate) fn crypt(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    unsafe {
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len().try_into()?,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output: CRYPT_INTEGER_BLOB = std::mem::zeroed();
        let ok = if encrypt {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        anyhow::ensure!(
            ok != 0,
            "Windows账号凭据保护失败: {}",
            std::io::Error::last_os_error()
        );
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData as _);
        Ok(result)
    }
}
/// 拒绝换行和超长凭据，先加密写入临时文件，完成后再替换已有会话。
static COOKIE_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn save_cookie(cookie: &str) -> Result<()> {
    let _lock = COOKIE_WRITE.lock().unwrap();
    save_cookie_to(cookie, &dir())
}
fn save_cookie_to(cookie: &str, directory: &Path) -> Result<()> {
    anyhow::ensure!(!cookie.contains(['\r', '\n']), "Cookie不能包含换行");
    anyhow::ensure!(cookie.len() <= 64 * 1024, "Cookie超过64KiB限制");
    let path = directory.join("session.dpapi");
    fs::create_dir_all(&directory)
        .context(format!("创建账号存储目录失败：{}", directory.display()))?;
    let encrypted = crypt(cookie.as_bytes(), true)
        .context(format!("加密待保存的账号凭据失败：{}", path.display()))?;
    atomic_write(&path, &encrypted)
}
/// 缺少会话文件表示未登录；解密或解码失败应明确报错，不能伪装成空账号。
pub fn load_cookie() -> Result<String> {
    load_cookie_from(&dir())
}
fn load_cookie_from(directory: &Path) -> Result<String> {
    let path = directory.join("session.dpapi");
    let Some(data) = read_limited(&path, 128 * 1024).context("读取账号凭据文件失败")?
    else {
        return Ok(String::new());
    };
    let decrypted = crypt(&data, false).context(format!(
        "解密账号凭据失败（请使用保存该凭据的 Windows 用户）：{}",
        path.display()
    ))?;
    String::from_utf8(decrypted).context(format!("解码账号凭据失败：{}", path.display()))
}
/// 与手动换号保存共锁；迟到任务只能更新创建客户端时的原会话。
pub(crate) fn save_cookie_if_current(expected: &str, updated: &str) -> Result<()> {
    save_cookie_if_current_at(expected, updated, &dir())
}
fn save_cookie_if_current_at(expected: &str, updated: &str, directory: &Path) -> Result<()> {
    let _lock = COOKIE_WRITE.lock().unwrap();
    anyhow::ensure!(
        load_cookie_from(directory)? == expected,
        "账号已切换，拒绝保存旧会话设备指纹"
    );
    save_cookie_to(updated, directory)
}
// 旧版只配置一个轮询周期。先判断字段是否缺失，以免反序列化补上的默认值掩盖这个区别。
fn native_config(root: serde_json::Value) -> serde_json::Result<Config> {
    let shared_interval = root.get("red_poll_seconds").is_none();
    let mut c: Config = serde_json::from_value(root)?;
    if shared_interval {
        c.red_poll_seconds = c.poll_seconds;
    }
    Ok(c)
}
/// 测试入口默认按已暂停监控处理，只返回转换后的配置。
#[cfg(test)]
pub fn import(text: &str) -> Result<Config> {
    import_with_monitor(text, false)
}
#[cfg(test)]
pub fn import_with_monitor(text: &str, monitoring: bool) -> Result<Config> {
    Ok(import_settings(text, monitoring)?.0)
}
/// 支持原生房间号数组、旧脚本房间对象和外层 config 包装。返回配置及可选的范围变更提示。
pub fn import_settings(text: &str, monitoring: bool) -> Result<(Config, Option<&'static str>)> {
    // 先严格检查原生设置。脚本字段使用另一套键名，转换后再交给 Config::validate 规范化。
    let v: serde_json::Value = serde_json::from_str(text).context("配置文件 JSON 格式无效")?;
    let root = v.get("config").unwrap_or(&v);
    crate::settings::validate_fields(root)?;
    let rooms = root
        .get("rooms")
        .and_then(|x| x.as_array())
        .context("配置缺少rooms数组")?;
    let script = v["schema"] == "bili-lottery-config";
    if script {
        anyhow::ensure!(v["version"] == 1, "不支持的脚本配置版本");
    }
    let restricted = root
        .get("onlyCurrentRoom")
        .map(|x| x.as_bool().context("onlyCurrentRoom 必须是布尔值"))
        .transpose()?
        .unwrap_or(false);
    // 部分脚本也使用纯数字数组。脚本标记或「仅当前房间」限制都会使导入走下方要求暂停监控的分支。
    if !script && !restricted && rooms.iter().all(|r| r.is_number()) {
        let mut c = native_config(root.clone())?;
        c.validate()?;
        return Ok((c, None));
    }
    anyhow::ensure!(
        !monitoring,
        "脚本配置可能开启自动参与或关注，请先暂停监控再导入"
    );
    let mut c = Config::default();
    let flag = |obj: &serde_json::Value, k: &str, default: bool| -> Result<bool> {
        obj.get(k).map_or(Ok(default), |x| {
            x.as_bool()
                .with_context(|| format!("脚本配置 {k} 必须是布尔值"))
        })
    };
    for r in rooms {
        let id = r
            .as_u64()
            .or_else(|| {
                r.get("roomId")
                    .or_else(|| r.get("room_id"))
                    .or_else(|| r.get("id"))
                    .and_then(|x| {
                        x.as_u64()
                            .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
                    })
            })
            .context("存在无效房间号")?;
        if flag(r, "enabled", true)? {
            c.rooms.push(id);
            if flag(r, "notifyLive", false)? {
                c.live_notice_rooms.push(id);
            }
        }
    }
    // 只映射有对应含义的字段。旧脚本缺失的写入开关保持关闭。
    macro_rules! flags { ($($field:ident=>$key:literal),*) => {$(c.$field=flag(root,$key,c.$field)?;)*}; }
    flags!(auto_anchor=>"autoJoinAnchor",auto_red=>"autoJoinRedPocket",auto_follow=>"autoFollow",
        ignore_follow=>"ignoreFollow",ignore_guard=>"ignoreGuard",ignore_level=>"ignoreLevel",ignore_medal=>"ignoreMedal",
        notifications_enabled=>"notifyBrowser",notify_win=>"notifyAward",notify_live=>"notifyLive",
        notify_joined=>"notifyJoined",notify_failed=>"notifyFailed",log_discovery=>"logEventFound",
        log_join=>"logEventJoin",log_skipped=>"logEventSkip",log_room_events=>"logEventRoom",
        log_request_start=>"logRequestStart",log_request_end=>"logRequestEnd",log_network_poll=>"logNetworkPoll",
        log_network_result=>"logNetworkResult",log_network_write=>"logNetworkWrite",log_response_summary=>"logResponseSummary",
        log_merge_repeats=>"logMergeRepeats",log_detail_limit_enabled=>"logDetailLimitEnabled",
        log_smart_retention=>"smartLogRetention",log_running=>"logLevelRun",log_requests=>"logLevelReq",
        log_queue=>"logLevelQueue",log_responses=>"logLevelResp");
    c.result_check_enabled = !flag(root, "skipAwardResult", false)?;
    let anchor = flag(root, "notifyFoundAnchor", false)?;
    let red = flag(root, "notifyFoundRed", false)?;
    c.notify_discovery = anchor || red;
    c.discovery_kind = match (anchor, red) {
        (true, false) => "anchor",
        (false, true) => "red",
        _ => "both",
    }
    .into();
    if flag(root, "notifyOnlyFail", false)? {
        c.notify_joined = flag(root, "notifyJoined", false)?;
        c.notify_win = flag(root, "notifyAward", false)?;
    }
    if script {
        c.offline_red = true;
        c.min_remaining_seconds = 2;
    }
    let number = |key: &str, default: u64| -> Result<u64> {
        root.get(key).map_or(Ok(default), |x| {
            x.as_u64()
                .with_context(|| format!("脚本配置 {key} 必须是非负整数"))
        })
    };
    c.poll_seconds = number("pollInterval", if script { 10 } else { c.poll_seconds })?;
    c.idle_enabled = flag(root, "idleRoomEnabled", script)?;
    c.idle_after_seconds = number("idleRoomMinutes", 600)?;
    // 新版脚本仍沿用 idleRoomMinutes 键名，但与 dormantPollSeconds 同时出现时已按秒保存。
    // 只有旧脚本显式给出的分钟数需要换算，缺省值 600 本身就是秒数。
    if root.get("dormantPollSeconds").is_none() && root.get("idleRoomMinutes").is_some() {
        c.idle_after_seconds = c.idle_after_seconds.saturating_mul(60);
    }
    c.idle_poll_seconds = number("idlePollSeconds", 240)?;
    c.urgent_join_seconds = number("urgentJoinSeconds", 30)?;
    // 随机窗口允许小数分钟，先换算再取整，避免丢掉不足一分钟的等待时间。
    if let Some(minutes) = root.get("randomJoinMinutes") {
        let minutes = minutes.as_f64().context("随机参与窗口必须是数字")?;
        c.join_window_seconds = (minutes.max(0.) * 60.).round() as u64;
    } else if script {
        c.join_window_seconds = 60;
    }
    c.red_poll_seconds = number("redPollSeconds", c.red_poll_seconds)?;
    c.offline_poll_seconds = number("dormantPollSeconds", c.offline_poll_seconds)?;
    if !flag(root, "ignoreDormantRoom", true)? {
        c.offline_poll_seconds = c.poll_seconds.min(c.red_poll_seconds).max(30);
    }
    c.request_gap_ms = number("readRequestGapMs", c.request_gap_ms)?;
    c.log_limit = number("logLimit", c.log_limit as u64)? as usize;
    c.log_detail_limit = number("logDetailLimit", c.log_detail_limit as u64)? as usize;
    c.history_display_limit = number("recordLimit", c.history_display_limit)?;
    c.log_level = match number("logMinLevel", 0)? {
        0 => "all",
        1 => "normal",
        2 => "important",
        _ => anyhow::bail!("脚本日志级别无效"),
    }
    .into();
    // 桌面端没有浏览器当前页的概念。保留房间列表，关闭可能扩大操作范围的自动选项。
    let notice = if restricted {
        c.auto_anchor = false;
        c.auto_red = false;
        c.auto_follow = false;
        Some("已导入。桌面端无法限定浏览器当前房间，已关闭自动参与和自动关注，请核对房间范围后手动开启。")
    } else {
        None
    };
    c.validate()?;
    Ok((c, notice))
}
// 测试使用独立临时目录；覆盖受限读取、导入兼容、配置往返和 DPAPI 往返。
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_copy_preserves_unapplied_text_and_never_overwrites() {
        let sandbox = crate::webdav::tests::Sandbox::new();
        let draft = "  {\r\n  \"备注\": \"未完成的草稿\",\r\n";
        let path = save_json_copy(sandbox.0.join("我的 草稿"), draft).unwrap();
        assert_eq!(path, sandbox.0.join("我的 草稿.json"));
        assert!(save_json_copy(path.clone(), "{}").is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), draft);
        let upper = sandbox.0.join("副本.JSON");
        assert_eq!(save_json_copy(upper.clone(), "{}\n").unwrap(), upper);
        assert_eq!(fs::read_to_string(upper).unwrap(), "{}\n");
        assert!(save_json_copy(sandbox.0.join("missing").join("draft"), draft).is_err());
        assert_eq!(fs::read_dir(&sandbox.0).unwrap().count(), 2);
    }

    #[test]
    fn export_never_overwrites_an_existing_copy() {
        let dir = std::env::temp_dir().join(format!(
            "bili-export-{}-{}",
            std::process::id(),
            crate::model::now()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("export-config.json");
        let mut config = Config::default();
        let first = export_config(&config, &dir).unwrap();
        assert_eq!(first, path);
        let original = fs::read(&path).unwrap();
        config.rooms = vec![999];
        use std::os::windows::fs::OpenOptionsExt;
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let second = export_config(&config, &dir).unwrap();
        drop(lock);
        let third = export_config(&config, &dir).unwrap();
        assert_ne!(second, third);
        fs::remove_file(third).unwrap();
        assert_ne!(second, path);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(load_from(second.clone()).unwrap().rooms, [999]);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_file(second).unwrap();
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn failed_export_keeps_the_previous_copy() {
        let dir = std::env::temp_dir().join(format!("bili-export-fail-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("export-config.json");
        fs::write(&path, b"old").unwrap();
        let failed = write_then_publish(&path, b"new", |temp| {
            crate::database::backups::rename_new(temp, &path)
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn bounded_reads_preserve_missing_locked_and_oversized_file_errors() {
        use std::os::windows::fs::OpenOptionsExt;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("bili-bounded-read-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("data");
        assert_eq!(read_limited(&path, 4).unwrap(), None);
        fs::write(&path, b"1234").unwrap();
        assert_eq!(read_limited(&path, 4).unwrap().unwrap(), b"1234");
        assert!(read_limited(&path, 3).is_err());
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(read_limited(&path, 4).is_err());
        drop(lock);
        assert!(read_limited(&directory, 4).is_err());
        fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn native_advanced_import_roundtrip() {
        let c = Config {
            rooms: vec![123],
            request_gap_ms: 4200,
            history_display_limit: 450,
            close_to_tray: false,
            websocket_limit: 0,
            offline_poll_seconds: 900,
            min_remaining_seconds: 15,
            exclude_keywords: "测试,兑换".into(),
            include_keywords: "手机\n现金".into(),
            ignore_fans_club: true,
            ignore_follow: true,
            log_discovery: false,
            log_skipped: false,
            log_room_events: false,
            result_check_enabled: false,
            result_check_seconds: 120,
            log_auto_scroll: false,
            ui_refresh_seconds: 10,
            ..Default::default()
        };
        let wrapped = serde_json::json!({"config":c});
        let read = import(&wrapped.to_string()).unwrap();
        assert_eq!(read.websocket_limit, 0);
        assert_eq!(read.offline_poll_seconds, 900);
        assert_eq!(read.min_remaining_seconds, 15);
        assert_eq!(read.exclude_keywords, "测试,兑换");
        assert!(read.ignore_follow);
        assert_eq!(read.include_keywords, "手机\n现金");
        assert!(read.ignore_fans_club);
        assert!(
            !read.log_discovery
                && !read.log_skipped
                && !read.log_room_events
                && !read.result_check_enabled
        );
        assert_eq!(read.result_check_seconds, 120);
        assert!(!read.log_auto_scroll);
        assert_eq!(read.ui_refresh_seconds, 10);
        assert_eq!(read.request_gap_ms, 4200);
        assert_eq!(read.history_display_limit, 450);
        assert!(!read.close_to_tray);
    }
    #[test]
    fn stored_custom_accent_survives_reload_and_return_to_preset() {
        let directory = std::env::temp_dir().join(format!("bili-accent-{}", std::process::id()));
        let mut config = Config::default();
        for color in ["#00aBcD", "violet"] {
            crate::settings::set(&mut config, "accent_color", color).unwrap();
            save_to(&config, directory.clone()).unwrap();
            config = load_from(directory.join("config.json")).unwrap();
            assert_eq!(config.accent_color, color);
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stored_request_gap_roundtrip_and_old_file_defaults() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("bili-request-gap-{}-{stamp}", std::process::id()));
        let path = directory.join("config.json");
        let c = Config {
            notifications_enabled: false,
            notify_win: false,
            notify_discovery: true,
            notify_stopped: false,
            notification_sound: false,
            notification_background_only: true,
            request_gap_ms: 4200,
            history_display_limit: 450,
            close_to_tray: false,
            ..Default::default()
        };
        save_to(&c, directory.clone()).unwrap();
        let read = load_from(path.clone()).unwrap();
        assert_eq!(read.request_gap_ms, 4200);
        assert_eq!(read.history_display_limit, 450);
        assert!(!read.close_to_tray);
        assert!(
            !read.notifications_enabled
                && !read.notify_win
                && !read.notify_stopped
                && !read.notification_sound
        );
        assert!(read.notify_discovery && read.notification_background_only);
        fs::write(&path, br#"{"rooms":[123]}"#).unwrap();
        let old = load_from(path.clone()).unwrap();
        assert_eq!(old.request_gap_ms, 1500);
        assert_eq!(old.history_display_limit, 300);
        assert!(old.close_to_tray);
        for (gap, expected) in [(0, 100), (u64::MAX, 10000)] {
            let c = Config {
                request_gap_ms: gap,
                ..Default::default()
            };
            save_to(&c, directory.clone()).unwrap();
            assert_eq!(load_from(path.clone()).unwrap().request_gap_ms, expected);
        }
        fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn imported_request_gap_defaults_and_bounds() {
        let old = import(r#"{"rooms":[123]}"#).unwrap();
        assert_eq!(old.request_gap_ms, 1500);
        assert_eq!(old.history_display_limit, 300);
        assert!(old.close_to_tray);
        for gap in [100, 1499, 1500, 4200, 10000] {
            let text = serde_json::json!({"rooms":[123],"request_gap_ms":gap}).to_string();
            assert_eq!(import(&text).unwrap().request_gap_ms, gap);
        }
        for gap in [0, 99, 10001, u64::MAX] {
            let text = serde_json::json!({"rooms":[123],"request_gap_ms":gap}).to_string();
            assert!(import(&text).is_err());
        }
    }
    #[test]
    fn buvid3_buvid4_session_update_roundtrips_dpapi_and_rejects_delayed_old_account() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "bili-buvid3-session-{}-{stamp}",
            std::process::id()
        ));
        let original = "DedeUserID=7; bili_jct=fixture-old";
        let updated = format!("{original}; buvid3=fixture-device3; buvid4=fixture-device4");
        {
            let _lock = COOKIE_WRITE.lock().unwrap();
            save_cookie_to(original, &directory).unwrap();
        }
        save_cookie_if_current_at(original, &updated, &directory).unwrap();
        assert_eq!(load_cookie_from(&directory).unwrap(), updated);
        let loaded = load_cookie_from(&directory).unwrap();
        assert!(
            loaded.contains("buvid3=fixture-device3") && loaded.contains("buvid4=fixture-device4")
        );
        let encrypted = fs::read(directory.join("session.dpapi")).unwrap();
        assert!(!encrypted
            .windows(updated.len())
            .any(|part| part == updated.as_bytes()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let target = directory.clone();
        let expected = updated.clone();
        let delayed = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
            save_cookie_if_current_at(
                &expected,
                "DedeUserID=7; buvid3=late3; buvid4=late4",
                &target,
            )
        });
        ready_rx.recv().unwrap();
        let new_account = "DedeUserID=8; bili_jct=fixture-new";
        {
            let _lock = COOKIE_WRITE.lock().unwrap();
            save_cookie_to(new_account, &directory).unwrap();
        }
        resume_tx.send(()).unwrap();
        assert!(delayed.join().unwrap().is_err());
        assert_eq!(load_cookie_from(&directory).unwrap(), new_account);
        fs::remove_dir_all(&directory).unwrap();
    }
    #[test]
    fn dpapi_roundtrip() {
        let input = b"test-session";
        assert_eq!(crypt(&crypt(input, true).unwrap(), false).unwrap(), input);
    }
    #[test]
    fn import_rooms() {
        let c =
            import(r#"{"rooms":[{"roomId":123,"enabled":true},{"roomId":456,"enabled":false}]}"#)
                .unwrap();
        assert_eq!(c.rooms, vec![123]);
        assert!(!c.auto_anchor);
    }
    #[test]
    fn old_intervals_and_independent_script_alerts() {
        let timers=import(r#"{"schema":"bili-lottery-config","version":1,"config":{"rooms":[],"randomJoinMinutes":0.5,"idleRoomMinutes":180,"dormantPollSeconds":240,"urgentJoinSeconds":15}}"#).unwrap();
        assert_eq!(
            import(r#"{"rooms":[{"roomId":2}],"idleRoomMinutes":3}"#)
                .unwrap()
                .idle_after_seconds,
            180
        );
        assert!(timers.idle_enabled);
        assert_eq!(
            (
                timers.join_window_seconds,
                timers.idle_after_seconds,
                timers.urgent_join_seconds
            ),
            (30, 180, 15)
        );
        assert_eq!(
            import(r#"{"rooms":[1],"poll_seconds":33}"#)
                .unwrap()
                .red_poll_seconds,
            33
        );
        let c =
            import(r#"{"rooms":[{"roomId":1}],"notifyFoundRed":true,"notifyFoundAnchor":false}"#)
                .unwrap();
        assert!(c.notify_discovery);
        assert_eq!(c.discovery_kind, "red");
    }
    #[test]
    fn script_settings_cannot_enable_writes_while_monitoring() {
        assert!(
            import_with_monitor(r#"{"rooms":[12],"auto_red":true}"#, true)
                .unwrap()
                .auto_red
        );
        for input in [
            r#"{"rooms":[{"roomId":12}],"autoFollow":true}"#,
            r#"{"schema":"bili-lottery-config","version":1,"config":{"rooms":[12],"autoJoinAnchor":true}}"#,
        ] {
            assert!(import_with_monitor(input, true)
                .unwrap_err()
                .to_string()
                .contains("暂停监控"));
            assert_eq!(import(input).unwrap().rooms, [12]);
        }
    }
    #[test]
    fn current_room_scope_never_expands_to_all_rooms() {
        for rooms in [
            serde_json::json!([7, 8]),
            serde_json::json!([{"roomId":7},{"roomId":8},{"roomId":9,"enabled":false}]),
        ] {
            let root = serde_json::json!({"rooms":rooms,"onlyCurrentRoom":true,"autoJoinAnchor":true,"autoJoinRedPocket":true,"autoFollow":true});
            for value in [
                root.clone(),
                serde_json::json!({"schema":"bili-lottery-config","version":1,"config":root}),
            ] {
                let (c, note) = import_settings(&value.to_string(), false).unwrap();
                assert_eq!(c.rooms, [7, 8]);
                assert!(!c.auto_anchor && !c.auto_red && !c.auto_follow);
                assert!(note.unwrap().contains("当前房间"));
                assert!(import_settings(&value.to_string(), true).is_err());
            }
        }
        assert!(import(r#"{"rooms":[7],"onlyCurrentRoom":"true"}"#).is_err());
    }
    #[test]
    fn script_config_roundtrip() {
        let cfg=import(r#"{"schema":"bili-lottery-config","version":1,"config":{"rooms":[{"roomId":"22","notifyLive":true},{"roomId":12,"enabled":false,"notifyLive":true}],"autoJoinAnchor":true,"autoJoinRedPocket":true,"autoFollow":false,"skipAwardResult":true,"ignoreGuard":true,"pollInterval":10,"redPollSeconds":45,"readRequestGapMs":500,"logMinLevel":2}}"#).unwrap();
        assert!(
            cfg.auto_anchor
                && cfg.auto_red
                && !cfg.auto_follow
                && !cfg.result_check_enabled
                && cfg.ignore_guard
                && cfg.offline_red
        );
        assert_eq!(cfg.rooms, [22]);
        assert_eq!(cfg.live_notice_rooms, [22]);
        assert_eq!(cfg.log_level, "important");
        assert_eq!(
            (cfg.poll_seconds, cfg.red_poll_seconds, cfg.request_gap_ms),
            (10, 45, 500)
        );
        let val = serde_json::to_value(&cfg).unwrap();
        assert_eq!(
            serde_json::to_value(import(&val.to_string()).unwrap()).unwrap(),
            val
        );
        assert!(import(r#"{"rooms":[{"roomId":22}],"autoFollow":"true"}"#).is_err());
        assert!(
            import(r#"{"schema":"bili-lottery-config","version":2,"config":{"rooms":[]}}"#)
                .is_err()
        );
    }
}
