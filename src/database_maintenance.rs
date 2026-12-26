//! 扫描不读取文件内容；图片清理只接受刚预览的快照，数据库维护和备份验证仅在隔离副本执行。
use super::{exists, file_revision, plain_dir, restore_identity, sidecars_safe, BackupRevision};
use crate::{backup_bundle, database as db, record::Record};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs, io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 32;
const CLEAN_BATCH: usize = 500;
const OLD: Duration = Duration::from_secs(30 * 86400);

#[path = "data_location.rs"]
pub(crate) mod location;

#[derive(Default, Debug)]
struct Size {
    files: usize,
    bytes: u64,
}

impl Size {
    fn add(&mut self, bytes: u64) {
        self.files += 1;
        self.bytes = self.bytes.saturating_add(bytes);
    }
    fn label(&self) -> String {
        format!("{} 个文件 · {}", self.files, size(self.bytes))
    }
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024. * 1024.))
    }
}

// 只按目录项元数据盘点，不跟随目录联接、符号链接或其他重解析点。
// 图片扫描只进入三个已知目录及规范 UID 目录；不会递归打开网页登录或账号目录。
fn scan(
    root: &Path,
    images_only: bool,
    mut visit: impl FnMut(&Path, &fs::Metadata),
) -> Result<bool> {
    plain_dir(root)?;
    let mut remaining = MAX_ENTRIES;
    let mut incomplete = false;
    let mut stack = vec![root.to_owned()];
    while let Some(path) = stack.pop() {
        let entries = match plain_dir(&path).and_then(|_| Ok(fs::read_dir(&path)?)) {
            Ok(entries) => entries,
            Err(error) if path == root => return Err(error),
            Err(_) => {
                incomplete = true;
                continue;
            }
        };
        for item in entries {
            if remaining == 0 {
                return Ok(true);
            }
            remaining -= 1;
            let Ok(entry) = item else {
                incomplete = true;
                continue;
            };
            let path = entry.path();
            let relative = path.strip_prefix(root)?;
            let Ok(meta) = entry.metadata() else {
                incomplete = true;
                continue;
            };
            if images_only
                && ((meta.is_dir() && !image_directory(relative))
                    || (!meta.is_dir() && relative.components().count() == 1))
            {
                continue;
            }
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                incomplete = true;
            } else if meta.is_file() {
                visit(relative, &meta);
            } else if meta.is_dir() && relative.components().count() <= MAX_DEPTH {
                stack.push(path);
            } else {
                incomplete = true;
            }
        }
    }
    Ok(incomplete)
}

fn canonical_number(text: &str) -> bool {
    text.parse::<u64>().is_ok_and(|v| v.to_string() == text)
}

fn uid_folder(name: &str) -> bool {
    name.strip_prefix("uid-")
        .is_some_and(|n| n != "0" && canonical_number(n))
}

fn image_directory(path: &Path) -> bool {
    let mut parts = path.iter();
    let top = parts.next().and_then(|p| p.to_str());
    match (top, parts.next()) {
        (Some("avatars" | "live-avatars" | "prize-images"), None) => true,
        (Some("avatars"), Some(uid)) => {
            uid.to_str().is_some_and(uid_folder) && parts.next().is_none()
        }
        _ => false,
    }
}

#[derive(Default, Debug)]
pub(crate) struct ImagePreview {
    avatars: Size,
    prizes: Size,
    old: Size,
    batch: Vec<(PathBuf, BackupRevision)>,
    ignored: usize,
    incomplete: bool,
}

impl ImagePreview {
    pub(crate) fn count(&self) -> usize {
        self.batch.len()
    }

    pub(crate) fn clean(self, dir: &Path) -> String {
        let total = self.batch.len();
        let mut deleted = Size::default();
        for (path, revision) in self.batch {
            if delete_old_image(dir, &path, &revision).is_ok() {
                deleted.add(revision.size);
            }
        }
        format!(
            "已清理 {}，跳过 {} 项（已变化、占用或无法删除）。请重新扫描以获取最新统计。",
            deleted.label(),
            total - deleted.files
        )
    }

    pub(crate) fn summary(&self) -> String {
        format!(
            "头像缓存：{}\n奖品缓存：{}\n其中至少 30 天未修改：{}（按修改时间估算，不代表未使用）\n忽略 {} 个非缓存或非独立文件。{}仅预览，未删除图片。",
            self.avatars.label(), self.prizes.label(), self.old.label(), self.ignored,
            if self.incomplete { "扫描不完整，已跳过链接、不可读或超限项目。" } else { "" }
        )
    }
}

// 逐级固定父目录，不共享删除权限；用同一个独占句柄复核身份和标记删除，绝不按文件名重开。
fn delete_old_image(dir: &Path, relative: &Path, expected: &BackupRevision) -> Result<()> {
    ensure!(image_kind(relative).is_some(), "非缓存图片");
    let mut dirs = Vec::new();
    let mut path = dir.to_path_buf();
    for part in std::iter::once(std::ffi::OsStr::new(""))
        .chain(relative.parent().context("缺少缓存目录")?.iter())
    {
        path.push(part);
        let handle = fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let meta = handle.metadata()?;
        ensure!(
            meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "非普通目录"
        );
        dirs.push(handle);
    }
    let file = fs::File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir.join(relative))?;
    ensure!(
        super::handle_revision(&file)?.as_ref() == Some(expected)
            && file.metadata()?.modified()?.elapsed()? >= OLD,
        "缓存已更新"
    );
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // 句柄、结构体和长度在调用期间均有效；句柄关闭后才最终移除该文件。
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    };
    ensure!(ok != 0, "无法移除旧图片");
    Ok(())
}

fn image_kind(relative: &Path) -> Option<bool> {
    let mut parts = relative.iter();
    let top = parts.next()?.to_str()?;
    let name = parts.next()?.to_str()?;
    let digest = |s: &str| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    };
    if let Some(file) = parts.next() {
        let id = file.to_str()?.strip_suffix(".png")?;
        return (parts.next().is_none()
            && top == "avatars"
            && uid_folder(name)
            && (id == "legacy" || digest(id)))
        .then_some(false);
    }
    let stem = name.strip_suffix(".png")?;
    match top {
        "avatars" | "prize-images" if digest(stem.strip_prefix("v1-")?) => {
            Some(top == "prize-images")
        }
        "live-avatars" => {
            let (room, uid) = stem.split_once('-')?;
            (canonical_number(room) && canonical_number(uid) && uid != "0").then_some(false)
        }
        _ => None,
    }
}

pub(crate) fn images(dir: &Path) -> Result<ImagePreview> {
    let mut result = ImagePreview::default();
    let now = SystemTime::now();
    let incomplete = scan(dir, true, |relative, meta| {
        let Some(prize) = image_kind(relative) else {
            result.ignored += 1;
            return;
        };
        // 不把指向其他数据的硬链接计入可回收空间。
        let revision = match file_revision(&dir.join(relative)) {
            Ok(Some(revision)) => revision,
            other => {
                result.ignored += 1;
                result.incomplete |= other.is_err();
                return;
            }
        };
        if prize {
            &mut result.prizes
        } else {
            &mut result.avatars
        }
        .add(meta.len());
        if meta
            .modified()
            .ok()
            .and_then(|time| now.duration_since(time).ok())
            .is_some_and(|age| age >= OLD)
        {
            result.old.add(meta.len());
            if result.batch.len() < CLEAN_BATCH {
                result.batch.push((relative.to_owned(), revision));
            }
        }
    })?;
    result.incomplete |= incomplete;
    Ok(result)
}

#[derive(Default, Debug)]
pub(crate) struct DirectoryPlan {
    total: Size,
    databases: Size,
    backups: Size,
    caches: Size,
    private: Size,
    other: Size,
    pending: bool,
    incomplete: bool,
}

impl DirectoryPlan {
    pub(crate) fn summary(&self) -> String {
        format!(
            "已盘点：{}（逻辑大小）\n数据库与日志：{}\n备份目录：{}\n图片目录：{}\n本机凭据与网页登录：{}\n配置、导出和其他：{}\n{}{}迁移前请制作并验证备份，使用本机私有的新目录。原目录保留，请勿交替使用新旧版本。",
            self.total.label(), self.databases.label(), self.backups.label(), self.caches.label(),
            self.private.label(), self.other.label(),
            if self.incomplete { "扫描不完整，已跳过链接、不可读或超限项目；请先核对。\n" } else { "" },
            if self.pending { "发现未完成的恢复记录，请先重启并完成恢复，暂勿迁移。\n" } else { "" }
        )
    }
}

pub(crate) fn directory(dir: &Path) -> Result<DirectoryPlan> {
    plain_dir(dir)?;
    let mut result = DirectoryPlan::default();
    result.pending = exists(&dir.join("bundle-recovery.json"))?;
    result.incomplete = scan(dir, false, |relative, meta| {
        let top = relative
            .iter()
            .next()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let category = match top {
            "data.db" | "data.db-wal" | "data.db-shm" | "data.db-journal" | "logs.db"
            | "logs.db-wal" | "logs.db-shm" | "logs.db-journal"
                if relative.components().count() == 1 =>
            {
                &mut result.databases
            }
            "backups" => &mut result.backups,
            "avatars" | "live-avatars" | "prize-images" => &mut result.caches,
            "WebLogin" | "session.dpapi" | "webdav.dpapi" => &mut result.private,
            _ => &mut result.other,
        };
        category.add(meta.len());
        result.total.add(meta.len());
    })?;
    Ok(result)
}

// 只有独占创建成功的目录才允许清理。所有 SQLite 句柄由 work 持有，返回时先关闭再清理。
fn isolated<T>(source: &Path, work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let temp = std::env::temp_dir();
    plain_dir(&temp)?;
    ensure!(
        !temp.canonicalize()?.starts_with(source.canonicalize()?),
        "临时目录位于数据目录内，已取消预演"
    );
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let sandbox = temp.join(format!(
        "bili-maintenance-{}-{stamp}-{seq}",
        std::process::id()
    ));
    fs::create_dir(&sandbox).context("无法新建隔离目录")?;
    let result = plain_dir(&sandbox).and_then(|_| work(&sandbox));
    plain_dir(&sandbox)
        .and_then(|_| Ok(fs::remove_dir_all(&sandbox)?))
        .context("隔离副本未能清理，请检查系统临时目录中的 bili-maintenance 文件夹")?;
    result
}

// 关闭写入和删除共享，再复核选择时的文件身份；绝不让 SQLite 直接打开待验证的备份。
fn copy_stable(source: &Path, expected: &BackupRevision, target: &Path) -> Result<()> {
    let mut input = fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ)
        .open(source)
        .context("文件正被写入或不可读，请稍后重试")?;
    ensure!(
        file_revision(source)?.as_ref() == Some(expected),
        "文件已变化，请重新扫描"
    );
    let mut output = fs::File::create_new(target)?;
    let copied = io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    ensure!(
        copied == expected.size && file_revision(source)?.as_ref() == Some(expected),
        "复制期间文件已变化，请重新扫描"
    );
    Ok(())
}

fn integrity(conn: &Connection) -> Result<()> {
    db::verify(conn)?;
    let check: String = conn.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    ensure!(check == "ok", "数据库完整性检查失败");
    ensure!(
        !conn.prepare("PRAGMA foreign_key_check")?.exists([])?,
        "数据库外键检查失败"
    );
    Ok(())
}

fn counts(conn: &Connection) -> Result<(u64, u64, u64)> {
    Ok(conn.query_row("SELECT count(*),count(*) FILTER (WHERE status='win'),
         (SELECT count(*) FROM operation_logs)+(SELECT count(*) FROM medal_tasks) FROM lottery_records",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
}

#[derive(Debug)]
pub(crate) struct DatabasePreview {
    history_days: u64,
    log_days: u64,
    records: u64,
    wins: u64,
    removed: u64,
    removed_logs: u64,
    reusable: u64,
}

impl DatabasePreview {
    pub(crate) fn summary(&self) -> String {
        format!(
            "1. 隔离快照完整性检查通过：共 {} 条记录，中奖 {} 次。\n2. 以当前保留期预演（0 天表示不清理）：历史 {} 天，预计清理 {} 条；操作日志与勋章任务 {} 天，预计清理 {} 条。\n3. 预演后库内空闲页约 {}，不等同于可释放磁盘空间。请先备份再调整保留期；本次未清理主库。",
            self.records, self.wins, self.history_days, self.removed, self.log_days, self.removed_logs, size(self.reusable)
        )
    }
}

/// 已关闭的库原样复制，避免只读打开 WAL 库也新建边车；活动库通过在线备份包含已提交 WAL。
fn snapshot(dir: &Path, sandbox: &Path) -> Result<()> {
    let source = dir.join("data.db");
    let target = sandbox.join("data.db");
    let revision = file_revision(&source)?.context("主库不是独立普通文件")?;
    ensure!(
        sidecars_safe(&source, true)? && !exists(&dir.join("data.db-journal"))?,
        "主库日志不安全或尚未恢复"
    );
    if !exists(&dir.join("data.db-wal"))? {
        copy_stable(&source, &revision, &target)?;
        ensure!(
            !exists(&dir.join("data.db-wal"))? && !exists(&dir.join("data.db-journal"))?,
            "数据库正在写入，请重试"
        );
    } else {
        ensure!(
            exists(&dir.join("data.db-shm"))?,
            "WAL 缺少共享索引，请在正常打开账本后重试"
        );
        let conn = Connection::open_with_flags(
            &source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        let tx = conn.unchecked_transaction()?;
        db::verify(&tx)?;
        db::backup_to(&tx, &target)?;
    }
    Ok(())
}

/// 使用真实保留期算法，所有写操作（包括旧库迁移、同步标记清理）只作用于沙箱内快照。
pub(crate) fn database(
    dir: &Path,
    history_days: u64,
    log_days: u64,
    now: u64,
) -> Result<DatabasePreview> {
    plain_dir(dir)?;
    backup_bundle::ensure_no_pending(dir)?;
    isolated(dir, |sandbox| {
        snapshot(dir, sandbox).context("无法取得独立主库快照，请检查数据目录或稍后重试")?;
        let mut conn = db::open_existing(sandbox).context("隔离快照不能被当前版本打开")?;
        integrity(&conn)?;
        let (records, wins, logs) = counts(&conn)?;
        let removed = db::maintenance(&mut conn, history_days, log_days, now)? as u64;
        let (left, after_wins, after_logs) = counts(&conn)?;
        ensure!(
            records.checked_sub(left) == Some(removed) && wins == after_wins && logs >= after_logs,
            "维护预演数量核对失败"
        );
        integrity(&conn)?;
        let reusable = conn.query_row(
            "SELECT page_size * freelist_count FROM pragma_page_size(), pragma_freelist_count()",
            [],
            |r| r.get(0),
        )?;
        Ok(DatabasePreview {
            history_days,
            log_days,
            records,
            wins,
            removed,
            removed_logs: logs - after_logs,
            reusable,
        })
    })
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub id: String,
    pub bytes: u64,
    revision: BackupRevision,
}

fn bundle_name(id: &str) -> bool {
    let Some((stamp, pid)) = id
        .strip_prefix("bundle-")
        .and_then(|n| n.strip_suffix(".blb"))
        .and_then(|n| n.split_once('-'))
    else {
        return false;
    };
    stamp.parse::<u128>().is_ok_and(|n| n.to_string() == stamp)
        && pid.parse::<u32>().is_ok_and(|n| n.to_string() == pid)
}

/// 与恢复列表不同，这里只枚举规范命名的独立文件，保留尚未通过内容校验的候选供用户检查。
pub(crate) fn backups(dir: &Path) -> Result<Vec<Candidate>> {
    plain_dir(dir)?;
    let folder = dir.join("backups");
    if !exists(&folder)? {
        return Ok(Vec::new());
    }
    plain_dir(&folder)?;
    let mut candidates = Vec::new();
    for (index, item) in fs::read_dir(&folder)?.enumerate() {
        ensure!(index < MAX_ENTRIES, "备份目录条目过多，请先人工核对");
        let item = item?;
        let Ok(id) = item.file_name().into_string() else {
            continue;
        };
        if !bundle_name(&id) && restore_identity(&id).is_none() {
            continue;
        }
        if let Some(revision) = file_revision(&item.path())? {
            candidates.push(Candidate {
                id,
                bytes: revision.size,
                revision,
            });
        }
    }
    candidates.sort_unstable_by(|a, b| {
        b.revision
            .last_write
            .cmp(&a.revision.last_write)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(candidates)
}

#[derive(Debug)]
pub(crate) struct Verification {
    components: String,
    records: u64,
    wins: u64,
}

impl Verification {
    pub(crate) fn summary(&self) -> String {
        format!("隔离验证通过：{}。副本中共 {} 条记录，中奖 {} 次。\n仅在临时目录内试读或导入并核查，未替换本机数据库或配置。", self.components, self.records, self.wins)
    }
}

fn verify_copy(sandbox: &Path, bundle: bool) -> Result<Verification> {
    let components = if bundle {
        let loaded = backup_bundle::read(&sandbox.join("input.blb"))
            .context("备份包格式、组件或摘要校验失败")?;
        drop(db::open(sandbox)?);
        backup_bundle::apply(sandbox, &loaded).context("隔离导入备份包失败")?;
        let names: Vec<_> = loaded
            .values
            .keys()
            .map(|name| match name.as_str() {
                "records" => "抽奖记录及跟进",
                "medals" => "勋章",
                "configuration" => "配置",
                "preferences" => "界面偏好",
                _ => "未知组件",
            })
            .collect();
        format!("备份包（{}）", names.join("、"))
    } else {
        // 先检查原始格式，再试运行当前应用的打开/迁移路径，避免迁移掩盖损坏。
        let conn = db::read_only(sandbox)?;
        integrity(&conn)?;
        "完整数据库".to_owned()
    };
    let conn = db::open_existing(sandbox).context("当前版本无法打开隔离副本")?;
    integrity(&conn)?;
    let (records, wins, _) = counts(&conn)?;
    // SQLite 完整性通过不代表业务记录可解码。逐行检查，避免一次性收集全部历史。
    let mut stmt = conn.prepare("SELECT uid,room,kind,lot,status,payload FROM lottery_records")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let record: Record =
            serde_json::from_str(row.get_ref(5)?.as_str()?).context("参与记录无法解析")?;
        ensure!(
            row.get_ref(0)?.as_str()? == record.uid.to_string()
                && row.get_ref(1)?.as_str()? == record.room.to_string()
                && row.get_ref(2)?.as_str()? == record.kind
                && row.get_ref(3)?.as_str()? == record.id.to_string()
                && row.get_ref(4)?.as_str()? == record.status,
            "参与记录与索引信息不一致"
        );
    }
    Ok(Verification {
        components,
        records,
        wins,
    })
}

pub(crate) fn verify_backup(dir: &Path, selected: &Candidate) -> Result<Verification> {
    let bundle = bundle_name(&selected.id);
    ensure!(
        bundle || restore_identity(&selected.id).is_some(),
        "不支持该备份文件名"
    );
    plain_dir(dir)?;
    let folder = dir.join("backups");
    plain_dir(&folder)?;
    let source = folder.join(&selected.id);
    ensure!(
        !bundle || selected.revision.size <= backup_bundle::MAX_PACKAGE as u64,
        "备份包过大"
    );
    ensure!(
        bundle || sidecars_safe(&source, false)?,
        "完整备份存在同名 SQLite 日志，不能作为独立副本验证"
    );
    isolated(dir, |sandbox| {
        let target = sandbox.join(if bundle { "input.blb" } else { "data.db" });
        copy_stable(&source, &selected.revision, &target)?;
        let result = verify_copy(sandbox, bundle).map_err(|_| {
            anyhow::anyhow!(if bundle {
                "隔离验证失败，请检查备份包格式、组件、摘要及临时磁盘空间"
            } else {
                "隔离验证失败，请检查数据库来源、完整性、记录格式及临时磁盘空间"
            })
        })?;
        ensure!(
            file_revision(&source)?.as_ref() == Some(&selected.revision)
                && (bundle || sidecars_safe(&source, false)?),
            "验证期间备份已发生变化，请重新扫描"
        );
        Ok(result)
    })
}

#[cfg(test)]
#[path = "database_maintenance_tests.rs"]
mod tests;
