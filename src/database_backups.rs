//! 每日副本与手动备份共用在线备份流程。只有通过来源与完整性校验的每日副本参与轮转。
use super::{backup_to, read_only, verify};
use anyhow::{ensure, Context, Result};
use jiff::civil::Date;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::{
    fs, io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, MoveFileExW, ReplaceFileW, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

#[path = "database_maintenance.rs"]
pub(crate) mod maintenance;

const KEEP: usize = 7;

/// 已通过来源、完整性和独立文件检查的备份，供恢复向导展示与二次确认。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RestoreBackup {
    /// 精确文件名作为选择键，不接收任意路径。
    pub id: String,
    /// 用于展示的本地日期；每日副本直接使用文件名编码的日历日。
    pub date: Date,
    pub source: RestoreSource,
    pub records: u64,
    pub wins: u64,
    /// 只返回去重后的账号数量，不向预览结果暴露账号标识。
    pub accounts: u64,
    revision: BackupRevision,
}

// 记录卷号、文件身份、大小与最后写入时刻，复查预览到安装之间是否被替换或修改。
#[derive(Clone, Debug, PartialEq, Eq)]
struct BackupRevision {
    volume: u32,
    file_index: u64,
    size: u64,
    last_write: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreSource {
    Manual,
    Daily,
}

// 严格接受规范日期文件名；大小写、补零或无效日期均不能进入每日轮转。
pub(crate) fn daily_date(name: &str) -> Option<Date> {
    let text = name.strip_prefix("daily-")?.strip_suffix(".db")?;
    if text.len() != 10 {
        return None;
    }
    let day = text.parse::<Date>().ok()?;
    (day.to_string() == text).then_some(day)
}

// 拒绝目录联接和其他重解析点，避免备份或恢复写入被目录重定向。
fn plain_dir(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "数据或备份目录为链接或不是普通目录"
    );
    Ok(())
}

// 不跟随悬空链接。只有确实不存在时才允许在该位置创建文件。
pub(crate) fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// 只接受链接数为一的普通文件；临时打开的 File 持有 Win32 句柄并在返回时自动关闭。
fn file_revision(path: &Path) -> io::Result<Option<BackupRevision>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(None);
    }
    // MetadataExt 的硬链接计数尚未稳定。打开重解析点本身，再从同一句柄检查属性与链接数。
    let file = fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    handle_revision(&file)
}

fn handle_revision(file: &fs::File) -> io::Result<Option<BackupRevision>> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // 安全条件：file 在调用期间有效，info 是可写的同类型结构体。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY) != 0 || info.nNumberOfLinks != 1 {
        return Ok(None);
    }
    Ok(Some(BackupRevision {
        volume: info.dwVolumeSerialNumber,
        file_index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        last_write: (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
            | u64::from(info.ftLastWriteTime.dwLowDateTime),
    }))
}

fn plain_file(path: &Path) -> io::Result<bool> {
    Ok(file_revision(path)?.is_some())
}

fn sidecars_safe(path: &Path, live: bool) -> io::Result<bool> {
    // 在线主库允许正常的 WAL 等文件，独立副本则不应依赖或覆盖任何同名日志。
    for ext in ["db-wal", "db-shm", "db-journal"] {
        let sidecar = path.with_extension(ext);
        if exists(&sidecar)? && (!live || !plain_file(&sidecar)?) {
            return Ok(false);
        }
    }
    Ok(true)
}

// 只读校验独立副本，区分可隔离的损坏/异源库和必须保留重试的权限、占用或 I/O 错误。
fn valid_copy(path: &Path) -> Result<bool> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = Connection::open_with_flags(path, flags)?;
    let check = verify(&db).and_then(|()| {
        let result: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        Ok(result == "ok")
    });
    match check {
        // 来源或版本不符、文件损坏才允许隔离。锁冲突、权限和 I/O 错误留待重试。
        Err(e) => match e.downcast_ref::<rusqlite::Error>() {
            None => Ok(false),
            Some(err)
                if matches!(
                    err.sqlite_error_code(),
                    Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
                ) =>
            {
                Ok(false)
            }
            _ => Err(e),
        },
        ok => ok,
    }
}

// 手动备份只接受无多余前导零的纳秒时间戳，再按系统时区转成展示日期。
fn manual_date(name: &str) -> Option<(u128, Date)> {
    let value = name.strip_prefix("data-")?.strip_suffix(".db")?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let nanos = value.parse::<u128>().ok()?;
    if nanos.to_string() != value {
        return None;
    }
    let seconds = i64::try_from(nanos / 1_000_000_000).ok()?;
    let date = jiff::tz::TimeZone::try_system()
        .ok()?
        .to_datetime(jiff::Timestamp::from_second(seconds).ok()?)
        .date();
    Some((nanos, date))
}

fn restore_identity(name: &str) -> Option<(RestoreSource, Date)> {
    if let Some(day) = daily_date(name) {
        return Some((RestoreSource::Daily, day));
    }
    manual_date(name).map(|(_, day)| (RestoreSource::Manual, day))
}

// 先检查文件身份与边车，查询匿名汇总后关闭连接，再检查文件身份仍与读取前一致。
fn restore_metadata(path: &Path, id: &str) -> Result<RestoreBackup> {
    let revision = file_revision(path)?.context("备份不是独立普通文件（链接或硬链接）")?;
    ensure!(sidecars_safe(path, false)?, "备份存在同名 SQLite 日志文件");
    let (source, date) = restore_identity(id).context("备份文件名不受支持")?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    super::verify(&db)?;
    let check: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    ensure!(check == "ok", "备份完整性校验失败");
    let records: i64 =
        db.query_row("SELECT count(*) FROM lottery_records", [], |row| row.get(0))?;
    let wins: i64 = db.query_row(
        "SELECT count(*) FROM lottery_records WHERE status='win'",
        [],
        |row| row.get(0),
    )?;
    // v1 的附表由写连接逐步补建；预览只读检查白名单，不迁移或改写源备份。
    // 基础记录表仍为必需，已存在附表的 SQL 错误也必须正常上抛。
    let mut account_rows = String::from("SELECT uid FROM lottery_records");
    for table in [
        "medal_cache",
        "lottery_follows",
        "follow_reviews",
        "follow_extensions",
    ] {
        let present: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 COLLATE NOCASE)",
            [table],
            |row| row.get(0),
        )?;
        if present {
            account_rows.push_str(&format!(" UNION SELECT uid FROM {table}"));
        }
    }
    let accounts: i64 = db.query_row(
        &format!("SELECT count(DISTINCT uid) FROM ({account_rows})"),
        [],
        |row| row.get(0),
    )?;
    drop(db);
    ensure!(
        file_revision(path)?.as_ref() == Some(&revision),
        "备份在校验期间发生变化，请重新选择"
    );
    Ok(RestoreBackup {
        id: id.to_owned(),
        date,
        source,
        records: u64::try_from(records)?,
        wins: u64::try_from(wins)?,
        accounts: u64::try_from(accounts)?,
        revision,
    })
}

/// 只列出严格命名、独立且健康的副本，跳过单个不合格副本。
/// 临时文件和中断副本保持原样，不能因这些文件存在就隐藏其他有效备份。
pub(crate) fn restore_list(dir: &Path) -> Result<Vec<RestoreBackup>> {
    plain_dir(dir)?;
    let folder = dir.join("backups");
    if !exists(&folder)? {
        return Ok(Vec::new());
    }
    plain_dir(&folder)?;
    let mut entries = Vec::new();
    for item in fs::read_dir(&folder)? {
        let item = item?;
        let raw_name = item.file_name();
        let Some(name) = raw_name.to_str() else {
            continue;
        };
        let folded = name.to_ascii_lowercase();
        let recognized = (name.starts_with("daily-") && name.ends_with(".db"))
            || (name.starts_with("data-") && name.ends_with(".db"));
        if !recognized || folded != name || restore_identity(name).is_none() {
            continue;
        }
        let path = item.path();
        if let Ok(row) = restore_metadata(&path, name) {
            entries.push(row);
        }
    }
    entries.sort_unstable_by(|a, b| b.id.cmp(&a.id));
    Ok(entries)
}

/// 重新校验精确文件名对应的备份，返回当前预览元数据，不复用旧列表的校验结论。
pub(crate) fn restore_preview(dir: &Path, id: &str) -> Result<RestoreBackup> {
    ensure!(restore_identity(id).is_some(), "备份文件名不受支持");
    plain_dir(dir)?;
    let folder = dir.join("backups");
    plain_dir(&folder)?;
    let item = folder.join(id);
    ensure!(exists(&item)?, "所选备份已不存在");
    restore_metadata(&item, id)
}

// 恢复前逐一检查主库和现存 SQLite 边车，任何链接或非普通文件都阻止恢复。
fn validate_target_files(dir: &Path) -> Result<()> {
    for suffix in ["data.db", "data.db-wal", "data.db-shm", "data.db-journal"] {
        let path = dir.join(suffix);
        if exists(&path)? && !plain_file(&path)? {
            anyhow::bail!("当前数据库或日志文件不是独立普通文件，未执行恢复");
        }
    }
    Ok(())
}

/// 区分允许恢复的损坏/缺失主库与仅仅繁忙的健康主库。
/// 后者的检查点错误必须向上报告，不能误当成损坏而绕过安全准备。
fn current_is_healthy(dir: &Path) -> Result<bool> {
    let path = dir.join("data.db");
    if !exists(&path)? {
        return Ok(false);
    }
    ensure!(plain_file(&path)?, "当前数据库不是独立普通文件");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = match Connection::open_with_flags(&path, flags) {
        Ok(db) => db,
        Err(error) => {
            if matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
            ) {
                return Ok(false);
            }
            return Err(error).context("无法读取当前数据库，未执行恢复");
        }
    };
    let check = super::verify(&db).and_then(|()| {
        let result: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        Ok(result == "ok")
    });
    match check {
        Ok(ok) => Ok(ok),
        Err(error) => {
            if error.to_string().contains("数据库版本或来源不匹配")
                || error
                    .downcast_ref::<rusqlite::Error>()
                    .is_some_and(|error| {
                        matches!(
                            error.sqlite_error_code(),
                            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
                        )
                    })
            {
                Ok(false)
            } else {
                Err(error).context("当前数据库无法完成检查，未执行恢复")
            }
        }
    }
}

// 健康旧库先截断 WAL，再切换 DELETE 模式并确认无边车残留，不能带着未归并日志替换主库。
fn checkpoint_live(dir: &Path) -> Result<()> {
    let path = dir.join("data.db");
    ensure!(plain_file(&path)?, "当前数据库不是独立普通文件");
    ensure!(
        sidecars_safe(&path, true)?,
        "当前数据库日志不是独立普通文件"
    );
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    super::verify(&db)?;
    let (busy, _, _): (i64, i64, i64) =
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    ensure!(busy == 0, "当前数据库仍被占用，无法安全恢复");
    let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    ensure!(
        mode.eq_ignore_ascii_case("delete"),
        "无法关闭当前数据库 WAL 日志"
    );
    drop(db);
    ensure!(
        sidecars_safe(&path, false)?,
        "当前数据库仍有 SQLite 日志文件"
    );
    Ok(())
}

/// 复验确认结果后安装备份。健康旧库先生成可恢复的手动备份，再调用 Windows 原子替换。
/// 主库损坏或缺失时先隔离现存原始文件，再同卷安装新库。
/// 安装失败尽力将隔离文件移回；无法全部还原时明确报告保留位置。
/// 原始文件与新备份各自保留，避免将损坏库的日志混入新库。
pub(crate) fn restore_apply(
    dir: &Path,
    id: &str,
    expected_preview: &RestoreBackup,
) -> Result<RestoreBackup> {
    restore_apply_with_ops(dir, id, expected_preview, &mut NativeQuarantineOps)
}

fn restore_apply_with_ops(
    dir: &Path,
    id: &str,
    expected_preview: &RestoreBackup,
    ops: &mut impl QuarantineOps,
) -> Result<RestoreBackup> {
    ensure!(expected_preview.id == id, "确认的备份与预览选择不一致");
    let selected = restore_preview(dir, id)?;
    ensure!(
        &selected == expected_preview,
        "备份在预览后发生变化，请重新选择并确认"
    );
    validate_target_files(dir)?;
    let folder = dir.join("backups");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let snapshot = folder.join(format!("data-{stamp}.db"));
    let staging = folder.join(format!("restore-staging-{stamp}"));
    let ready = staging.join("data.db");
    ensure!(
        !exists(&snapshot)? && !exists(&staging)?,
        "恢复暂存目标已被占用"
    );
    fs::create_dir(&staging)?;
    let result = (|| -> Result<()> {
        // 在独占暂存目录生成并校验工作副本，替换时不再持有所选备份的打开句柄，源副本保持原样。
        let selected_path = folder.join(id);
        let source = Connection::open_with_flags(
            &selected_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        let rechecked = restore_metadata(&selected_path, id)?;
        ensure!(
            rechecked == *expected_preview,
            "所选备份在确认期间已发生变化"
        );
        backup_to(&source, &ready).context("准备恢复数据库失败")?;
        drop(source);
        ensure!(valid_copy(&ready)?, "恢复暂存副本校验失败");
        ensure!(
            file_revision(&selected_path)?.as_ref() == Some(&expected_preview.revision),
            "所选备份在复制期间已发生变化"
        );

        // 先只读检查；若先以写方式打开损坏的 WAL 主库，可能在原始日志被保留前就将其移除。
        let healthy = current_is_healthy(dir)?;
        if healthy {
            checkpoint_live(dir)?;
        }
        ensure!(
            file_revision(&selected_path)?.as_ref() == Some(&expected_preview.revision),
            "所选备份在准备恢复期间已发生变化"
        );
        validate_target_files(dir)?;
        if healthy {
            let current = super::read_only(dir)?;
            backup_to(&current, &snapshot).context("创建旧数据库回滚副本失败")?;
            drop(current);
            ensure!(
                valid_copy(&snapshot)?,
                "旧数据库回滚副本校验失败，未执行恢复"
            );
            ensure!(
                plain_file(&dir.join("data.db"))?,
                "当前数据库目标已发生变化"
            );
            ensure!(
                sidecars_safe(&dir.join("data.db"), false)?,
                "当前数据库仍有 SQLite 日志文件"
            );
            let wide = |path: &Path| {
                path.as_os_str()
                    .encode_wide()
                    .chain([0])
                    .collect::<Vec<_>>()
            };
            let (target, replacement) = (wide(&dir.join("data.db")), wide(&ready));
            // 不忽略文件元数据合并错误，失败时上报，并保留此前生成且已校验的回滚副本。
            // 安全条件：路径缓冲区均为零结尾 UTF-16，整个同步调用期间保持有效。
            if unsafe {
                ReplaceFileW(
                    target.as_ptr(),
                    replacement.as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error())
                    .context("Windows 原子替换数据库失败；原数据库及回滚副本均已保留");
            }
        } else {
            // 不把损坏主库及日志混入新库；将现存文件同卷移入不可被恢复列表识别的隔离目录。
            let quarantine = folder.join(format!("pre-restore-{stamp}"));
            quarantine_and_install(dir, &ready, &quarantine, ops)?;
        }
        Ok(())
    })();
    let _ = fs::remove_file(&ready);
    let _ = fs::remove_dir(&staging);
    result?;
    Ok(selected)
}

// 仅隔离步骤可替换文件操作，测试仍走完整恢复校验及真实的损坏库分支。
trait QuarantineOps {
    fn exists(&mut self, path: &Path) -> io::Result<bool> {
        exists(path)
    }
    fn plain_file(&mut self, path: &Path) -> io::Result<bool> {
        plain_file(path)
    }
    fn rename_new(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        rename_new(from, to)
    }
}

struct NativeQuarantineOps;
impl QuarantineOps for NativeQuarantineOps {}

fn quarantine_and_install(
    dir: &Path,
    ready: &Path,
    quarantine: &Path,
    ops: &mut impl QuarantineOps,
) -> Result<()> {
    ensure!(!exists(quarantine)?, "恢复隔离目录已被占用");
    fs::create_dir(quarantine)?;
    let mut moved = Vec::new();
    let result = (|| -> Result<()> {
        for suffix in ["data.db", "data.db-wal", "data.db-shm", "data.db-journal"] {
            let old = dir.join(suffix);
            if !ops
                .exists(&old)
                .with_context(|| format!("无法检查原文件 {}", old.display()))?
            {
                continue;
            }
            ensure!(
                ops.plain_file(&old)
                    .with_context(|| format!("无法检查原文件类型 {}", old.display()))?,
                "当前数据库或日志文件不是独立普通文件：{}",
                old.display()
            );
            ops.rename_new(&old, &quarantine.join(suffix))
                .with_context(|| format!("无法隔离原文件 {}", old.display()))?;
            moved.push(suffix);
        }
        ops.rename_new(ready, &dir.join("data.db"))
            .context("安装恢复数据库失败")?;
        Ok(())
    })();
    if let Err(error) = result {
        // 所有检查、文件类型和移动失败走同一出口；逆序补偿继续尝试每一项。
        let mut failures = Vec::new();
        for suffix in moved.iter().rev() {
            let retained = quarantine.join(suffix);
            let original = dir.join(suffix);
            if let Err(rollback) = ops.rename_new(&retained, &original) {
                failures.push(format!(
                    "{} -> {}：{rollback}",
                    retained.display(),
                    original.display()
                ));
            }
        }
        if !failures.is_empty() {
            return Err(error).context(format!(
                "恢复失败，回滚未完成；隔离目录 {}；未还原文件：{}",
                quarantine.display(),
                failures.join("；")
            ));
        }
        return match fs::remove_dir(quarantine) {
            Ok(()) => Err(error).context("恢复失败，已移动的原文件均已还原"),
            Err(cleanup) => Err(error).context(format!(
                "恢复失败，已移动的原文件均已还原；隔离目录 {} 清理失败：{cleanup}",
                quarantine.display()
            )),
        };
    }
    // 成功时非空目录保存原字节；空目录仅作尽力清理，不影响已安装的新库。
    if moved.is_empty() {
        let _ = fs::remove_dir(quarantine);
    }
    Ok(())
}

// 同卷更名，不允许覆盖校验后新出现的文件。
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let (from, to) = (wide(from), wide(to));
    // 安全条件：两个 UTF-16 缓冲区以零结尾，在调用期间均有效。
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// 先完成新副本，再隔离已确认损坏的同名旧副本；最终更名不允许覆盖新出现的目标文件。
fn publish(dir: &Path, output: &Path, repair: bool) -> Result<()> {
    let source = dir.join("data.db");
    ensure!(
        plain_file(&source)? && sidecars_safe(&source, true)?,
        "主库或日志文件不是独立普通文件"
    );
    let db = read_only(dir)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    // 独占暂存目录，防止上次异常退出的 partial 文件或 SQLite 边车影响新副本。
    let staging = output.with_extension(format!("staging-{stamp}"));
    fs::create_dir(&staging)?;
    let ready = staging.join("new.db");
    let result = (|| -> Result<()> {
        backup_to(&db, &ready)?;
        // 完成新副本校验后，才将原本损坏的文件另存，主库损坏时不动任何已有副本。
        ensure!(sidecars_safe(output, false)?, "备份位置已有同名数据库日志");
        if repair {
            let saved = output.with_extension(format!("invalid-{stamp}"));
            ensure!(
                plain_file(output)? && !valid_copy(output)?,
                "待修复的备份文件已变化"
            );
            rename_new(output, &saved)?;
        }
        rename_new(&ready, output)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&ready);
    }
    let _ = fs::remove_dir(staging);
    result
}

/// 返回 true 表示新增或重建，false 表示今日已有可用副本。
pub(crate) fn daily(dir: &Path, today: Date) -> Result<bool> {
    plain_dir(dir)?;
    let folder = dir.join("backups");
    if !exists(&folder)? {
        fs::create_dir(&folder)?;
    }
    plain_dir(&folder)?;
    let name = format!("daily-{today}.db");
    ensure!(daily_date(&name) == Some(today), "备份日期超出范围");
    let output = folder.join(&name);
    let mut history = Vec::new();
    let mut found = false;
    for item in fs::read_dir(&folder)? {
        let item = item?;
        if let Some(day) = item.file_name().to_str().and_then(daily_date) {
            if day == today {
                found = true;
            } else {
                history.push((day, item.path()));
            }
        }
    }
    // Windows 默认不区分大小写。不能接管与规范名称仅大小写不同的陌生文件。
    ensure!(
        found == exists(&output)? && sidecars_safe(&output, false)?,
        "今日备份位置被其他文件占用"
    );
    if found {
        ensure!(plain_file(&output)?, "今日备份不是独立普通文件");
    }
    let create = !found || !valid_copy(&output)?;
    if create {
        publish(dir, &output, found)?;
    }

    // 同日重启也补做未完成的轮转。保留今日及另外六个最近日期，避免调回系统时钟后删除今日副本。
    if history.len() >= KEEP {
        history.sort_unstable_by_key(|(day, _)| std::cmp::Reverse(*day));
        let mut kept = 1;
        for (_, path) in history {
            if !plain_file(&path)? || !sidecars_safe(&path, false)? || !valid_copy(&path)? {
                continue;
            }
            if kept < KEEP {
                kept += 1;
            } else {
                fs::remove_file(path).context("清理过期自动备份失败")?;
            }
        }
    }
    Ok(create)
}

#[cfg(test)]
mod tests {
    // 只使用独立临时数据目录，覆盖 WAL 快照、轮转、拒绝链接、恢复复验及损坏文件保留。
    use super::*;
    use crate::database::{backup, open, tests::Sandbox};
    use jiff::civil::date;
    use std::io::Write;
    use std::path::PathBuf;

    #[test]
    fn daily_is_idempotent_after_restart_and_includes_committed_wal() -> Result<()> {
        let dir = Sandbox::new();
        let db = open(&dir.0)?;
        db.execute_batch("INSERT INTO rooms VALUES('1','2','old','room')")?;
        let today = date(2024, 2, 29);
        assert!(daily(&dir.0, today)?);
        drop(db);
        let db = open(&dir.0)?;
        db.execute_batch("UPDATE rooms SET name='new'")?;
        assert!(!daily(&dir.0, today)?);
        assert!(daily(&dir.0, date(2024, 3, 1))?);
        for (day, expected) in [("2024-02-29", "old"), ("2024-03-01", "new")] {
            let path = dir.0.join(format!("backups/daily-{day}.db"));
            let saved = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let name: String = saved.query_row("SELECT name FROM rooms", [], |r| r.get(0))?;
            assert_eq!(name, expected);
        }
        Ok(())
    }

    #[test]
    fn rotation_only_counts_valid_daily_files_and_never_removes_manual_copies() -> Result<()> {
        let dir = Sandbox::new();
        let _db = open(&dir.0)?;
        let manual = backup(&dir.0)?;
        let bytes = fs::read(&manual)?;
        let folder = dir.0.join("backups");
        let other = [
            "daily-2023-02-29.db",
            "daily-2024-1-01.db",
            "daily-2024-01-01.db.bak",
            "daily-2024-01-02.partial",
            "DAILY-2024-01-03.db",
            "daily-2024-01-04.DB",
        ];
        for name in other {
            assert_eq!(daily_date(name), None);
            fs::write(folder.join(name), &bytes)?;
        }
        let broken = folder.join("daily-2024-04-08.db");
        fs::write(&broken, b"broken")?;
        let foreign = folder.join("daily-2024-03-31.db");
        Connection::open(&foreign)?.execute_batch("CREATE TABLE unrelated(id)")?;
        for d in [1, 2, 3, 4, 5, 6, 7, 9] {
            assert!(daily(&dir.0, date(2024, 4, d))?);
        }
        assert!(!folder.join("daily-2024-04-01.db").exists());
        for d in [2, 3, 4, 5, 6, 7, 9] {
            assert!(valid_copy(
                &folder.join(format!("daily-2024-04-{d:02}.db"))
            )?);
        }
        assert_eq!(fs::read(&broken)?, b"broken");
        assert!(foreign.is_file());
        assert_eq!(fs::read(manual)?, bytes);
        for name in other {
            assert_eq!(fs::read(folder.join(name))?, bytes);
        }
        Ok(())
    }

    #[test]
    fn repair_preserves_the_bad_copy_and_a_broken_source_never_replaces_a_snapshot() -> Result<()> {
        let dir = Sandbox::new();
        drop(open(&dir.0)?);
        let today = date(2024, 5, 1);
        let folder = dir.0.join("backups");
        let path = folder.join("daily-2024-05-01.db");
        assert!(daily(&dir.0, today)?);
        fs::write(&path, b"damaged backup")?;
        assert!(daily(&dir.0, today)?);
        assert!(valid_copy(&path)?);
        let saved = fs::read_dir(&folder)?
            .filter_map(io::Result::ok)
            .find(|item| {
                item.file_name()
                    .to_string_lossy()
                    .starts_with("daily-2024-05-01.invalid-")
            })
            .context("损坏的副本未保留")?;
        assert_eq!(fs::read(saved.path())?, b"damaged backup");
        let healthy = fs::read(&path)?;
        fs::write(dir.0.join("data.db"), b"damaged source")?;
        assert!(!daily(&dir.0, today)?);
        let tomorrow = date(2024, 5, 2);
        let next = folder.join("daily-2024-05-02.db");
        assert!(daily(&dir.0, tomorrow).is_err());
        assert!(!next.exists());
        fs::write(&next, b"do not remove")?;
        assert!(daily(&dir.0, tomorrow).is_err());
        assert_eq!(fs::read(next)?, b"do not remove");
        assert_eq!(fs::read(path)?, healthy);
        Ok(())
    }

    #[test]
    fn refuses_linked_targets_and_avoids_sidecar_collisions() -> Result<()> {
        let dir = Sandbox::new();
        let _db = open(&dir.0)?;
        let manual = backup(&dir.0)?;
        let folder = dir.0.join("backups");
        let collision = folder.join("collision");
        fs::write(&collision, b"keep")?;
        assert!(rename_new(&manual, &collision).is_err());
        assert_eq!(fs::read(&collision)?, b"keep");
        let linked = folder.join("daily-2024-04-01.db");
        fs::hard_link(&manual, &linked)?;
        assert!(daily(&dir.0, date(2024, 4, 1)).is_err());
        let journal = folder.join("daily-2024-04-02.db-journal");
        fs::write(&journal, b"keep")?;
        assert!(daily(&dir.0, date(2024, 4, 2)).is_err());
        assert_eq!(fs::read(journal)?, b"keep");
        for d in 3..=10 {
            daily(&dir.0, date(2024, 4, d))?;
        }
        assert_eq!(fs::read(linked)?, fs::read(manual)?);
        Ok(())
    }

    #[test]
    fn rejects_redirected_backup_directory() -> Result<()> {
        let dir = Sandbox::new();
        let outside = Sandbox::new();
        let _db = open(&dir.0)?;
        if let Err(e) = std::os::windows::fs::symlink_dir(&outside.0, dir.0.join("backups")) {
            if e.raw_os_error() == Some(1314) {
                return Ok(()); // 未开启开发者模式的普通账户可能没有创建符号链接的权限。
            }
            return Err(e.into());
        }
        assert!(daily(&dir.0, date(2024, 4, 1)).is_err());
        assert!(fs::read_dir(&outside.0)?.next().is_none());
        Ok(())
    }

    #[test]
    fn restore_list_returns_verified_anonymous_preview_and_rejects_staging() -> Result<()> {
        let dir = Sandbox::new();
        let db = open(&dir.0)?;
        db.execute_batch(
            "INSERT INTO lottery_records(seq,uid,room,kind,lot,status,updated,ends,battery,payload)
                VALUES(1,'11','22','red','33','win',1,0,NULL,'{}'),
                      (2,'11','22','red','34','lose',2,0,NULL,'{}');
             INSERT INTO medal_cache(uid,payload) VALUES('44',X'00');",
        )?;
        let manual = backup(&dir.0)?;
        let daily_name = "daily-2024-03-04.db";
        assert!(daily(&dir.0, date(2024, 3, 4))?);
        let rows = restore_list(&dir.0)?;
        assert_eq!(rows.len(), 2);
        let manual_name = manual.file_name().unwrap().to_string_lossy().into_owned();
        let manual_row = rows.iter().find(|row| row.id == manual_name).unwrap();
        assert_eq!(manual_row.source, RestoreSource::Manual);
        assert_eq!(
            (manual_row.records, manual_row.wins, manual_row.accounts),
            (2, 1, 2)
        );
        assert!(rows
            .iter()
            .any(|row| row.id == daily_name && row.source == RestoreSource::Daily));
        let preview = restore_preview(&dir.0, &manual_name)?;
        assert_eq!(&preview, manual_row);
        drop(db);

        fs::write(dir.0.join("data.restore-staging-123.db"), b"stale")?;
        fs::write(folder_part(&dir.0, "daily-copy.partial"), b"stale")?;
        fs::create_dir(folder_part(&dir.0, "daily-2024-03-05.staging-1"))?;
        assert_eq!(restore_list(&dir.0)?, rows);
        Ok(())
    }

    fn legacy_restore_backup(dir: &Path, id: &str, extra: &str) -> Result<PathBuf> {
        let folder = dir.join("backups");
        fs::create_dir_all(&folder)?;
        let path = folder.join(id);
        let db = Connection::open(&path)?;
        db.execute_batch(
            "CREATE TABLE lottery_records(
                seq INTEGER PRIMARY KEY, uid TEXT NOT NULL, room TEXT NOT NULL,
                kind TEXT NOT NULL, lot TEXT NOT NULL, status TEXT NOT NULL,
                updated INTEGER NOT NULL, ends INTEGER NOT NULL, battery INTEGER,
                payload TEXT NOT NULL CHECK(json_valid(payload)), UNIQUE(uid,room,kind,lot));
             CREATE TABLE operation_logs(at INTEGER NOT NULL, uid TEXT NOT NULL,
                room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL, status TEXT NOT NULL);
             PRAGMA application_id=1112298066; PRAGMA user_version=1;",
        )?;
        db.execute_batch(extra)?;
        Ok(path)
    }

    #[test]
    fn restore_legacy_v1_empty_and_populated_backups_stay_read_only() -> Result<()> {
        for (rows, counts) in [
            ("", (0, 0, 0)),
            (
                "INSERT INTO lottery_records VALUES
                (1,'11','22','red','31','win',1,0,NULL,'{}'),
                (2,'11','22','red','32','lose',1,0,NULL,'{}'),
                (3,'44','22','red','33','lose',1,0,NULL,'{}');",
                (3, 1, 2),
            ),
        ] {
            let dir = Sandbox::new();
            let id = "daily-2024-03-04.db";
            let path = legacy_restore_backup(&dir.0, id, rows)?;
            let bytes = fs::read(&path)?;
            let preview = restore_preview(&dir.0, id)?;
            assert_eq!((preview.records, preview.wins, preview.accounts), counts);
            assert_eq!(restore_list(&dir.0)?, vec![preview]);
            assert_eq!(fs::read(&path)?, bytes);
            assert!(sidecars_safe(&path, false)?);
        }
        Ok(())
    }

    #[test]
    fn restored_v1_supports_maintenance_rooms_and_medal_export_without_changing_source() -> Result<()> {
        let dir = Sandbox::new();
        let id = "daily-2024-03-04.db";
        let path = legacy_restore_backup(&dir.0, id, "")?;
        let bytes = fs::read(&path)?;
        let preview = restore_preview(&dir.0, id)?;
        restore_apply(&dir.0, id, &preview)?;
        let mut db = crate::database::open_existing(&dir.0)?;
        crate::database::maintenance(&mut db, 0, 1, 172800)?;
        assert!(crate::database::saved_hosts(&db, &[1])?.is_empty());
        let loaded = crate::backup_bundle::capture(&dir.0, &Default::default())?;
        assert_eq!(loaded.values["medals"], serde_json::json!({"caches":[],"tasks":[]}));
        assert_eq!(fs::read(&path)?, bytes);
        Ok(())
    }

    #[test]
    fn restore_preview_counts_each_supported_optional_table_subset() -> Result<()> {
        let tables = [
            "medal_cache",
            "lottery_follows",
            "follow_reviews",
            "follow_extensions",
        ];
        for mask in 1u32..16 {
            let dir = Sandbox::new();
            let id = "daily-2024-03-04.db";
            let mut extra = String::from(
                "INSERT INTO lottery_records VALUES(1,'11','22','red','31','win',1,0,NULL,'{}');",
            );
            for (index, table) in tables.iter().enumerate() {
                if mask & (1 << index) != 0 {
                    extra.push_str(&format!(
                        "CREATE TABLE {table}(uid TEXT); INSERT INTO {table} VALUES('11'),('44'),('{}');",
                        100 + index
                    ));
                }
            }
            let path = legacy_restore_backup(&dir.0, id, &extra)?;
            let bytes = fs::read(&path)?;
            let preview = restore_preview(&dir.0, id)?;
            assert_eq!((preview.records, preview.wins), (1, 1));
            assert_eq!(
                preview.accounts,
                u64::from(mask.count_ones()) + 2,
                "mask {mask}"
            );
            assert_eq!(restore_list(&dir.0)?, vec![preview]);
            assert_eq!(fs::read(&path)?, bytes, "mask {mask}");
        }
        Ok(())
    }

    #[test]
    fn restore_preview_current_schema_deduplicates_all_account_sources() -> Result<()> {
        let dir = Sandbox::new();
        let db = open(&dir.0)?;
        db.execute_batch(
            "INSERT INTO lottery_records(seq,uid,room,kind,lot,status,updated,ends,battery,payload)
                VALUES(1,'11','22','red','33','win',1,0,NULL,'{}');
             INSERT INTO medal_cache VALUES('11',X'00'),('44',X'00');
             INSERT INTO lottery_follows(uid,target,created,ends) VALUES('44','1',1,2);
             INSERT INTO follow_reviews VALUES('55','1','22','red','33',1);
             INSERT INTO follow_extensions VALUES('55','1',2),('66','1',2);",
        )?;
        let path = backup(&dir.0)?;
        let id = path.file_name().unwrap().to_str().unwrap();
        let bytes = fs::read(&path)?;
        let preview = restore_preview(&dir.0, id)?;
        assert_eq!((preview.records, preview.wins, preview.accounts), (1, 1, 4));
        assert_eq!(restore_list(&dir.0)?, vec![preview]);
        assert_eq!(fs::read(&path)?, bytes);
        Ok(())
    }

    #[test]
    fn restore_preview_propagates_sql_errors_and_requires_base_table() -> Result<()> {
        let dir = Sandbox::new();
        let good = legacy_restore_backup(&dir.0, "daily-2024-03-01.db", "")?;
        for (id, extra) in [
            (
                "daily-2024-03-02.db",
                "CREATE TABLE medal_cache(other TEXT);",
            ),
            ("daily-2024-03-03.db", "DROP TABLE lottery_records;"),
        ] {
            let path = legacy_restore_backup(&dir.0, id, extra)?;
            let bytes = fs::read(&path)?;
            let error = restore_preview(&dir.0, id).unwrap_err();
            assert!(
                error.downcast_ref::<rusqlite::Error>().is_some(),
                "{error:#}"
            );
            assert_eq!(fs::read(&path)?, bytes);
        }
        let rows = restore_list(&dir.0)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, good.file_name().unwrap().to_str().unwrap());
        Ok(())
    }

    fn folder_part(dir: &Path, name: &str) -> PathBuf {
        dir.join("backups").join(name)
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum QuarantineFailure {
        None,
        Exists,
        Metadata,
        FileType,
        Move,
        Install,
    }

    struct FaultQuarantineOps {
        dir: PathBuf,
        failure: QuarantineFailure,
        rollback_failure: bool,
        rollback_collision: bool,
        moves: Vec<(PathBuf, PathBuf)>,
    }

    impl FaultQuarantineOps {
        fn new(dir: &Path, failure: QuarantineFailure) -> Self {
            Self {
                dir: dir.to_owned(),
                failure,
                rollback_failure: false,
                rollback_collision: false,
                moves: Vec::new(),
            }
        }
    }

    impl QuarantineOps for FaultQuarantineOps {
        fn exists(&mut self, path: &Path) -> io::Result<bool> {
            if self.failure == QuarantineFailure::Exists && path == self.dir.join("data.db-shm") {
                return Err(io::Error::other("injected exists failure"));
            }
            exists(path)
        }
        fn plain_file(&mut self, path: &Path) -> io::Result<bool> {
            if path == self.dir.join("data.db-shm") {
                if self.failure == QuarantineFailure::Metadata {
                    return Err(io::Error::other("injected metadata failure"));
                }
                if self.failure == QuarantineFailure::FileType {
                    return Ok(false);
                }
            }
            plain_file(path)
        }
        fn rename_new(&mut self, from: &Path, to: &Path) -> io::Result<()> {
            self.moves.push((from.to_owned(), to.to_owned()));
            if self.failure == QuarantineFailure::Move && from == self.dir.join("data.db-shm") {
                return Err(io::Error::other("injected quarantine move failure"));
            }
            let rollback = from
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name.to_string_lossy().starts_with("pre-restore-"));
            if rollback && self.rollback_failure && to == self.dir.join("data.db-shm") {
                return Err(io::Error::other("injected rollback move failure"));
            }
            if rollback && self.rollback_collision && to == self.dir.join("data.db") {
                fs::write(to, b"concurrent main file")?;
            }
            if !rollback
                && self.failure == QuarantineFailure::Install
                && to == self.dir.join("data.db")
            {
                return Err(io::Error::other("injected install failure"));
            }
            rename_new(from, to)
        }
    }

    const ORIGINAL_SIDECARS: [(&str, &[u8]); 1] = [("data.db-shm", b"original orphan shm bytes")];

    fn incompatible_restore_fixture() -> Result<(Sandbox, String, RestoreBackup, Vec<u8>)> {
        let dir = Sandbox::new();
        // 可恢复备份来自另一个目录，目标库从未由应用 open() 设置为 WAL。
        let source = Sandbox::new();
        let db = open(&source.0)?;
        db.execute_batch("INSERT INTO rooms VALUES('1','2','saved','room')")?;
        let path = backup(&source.0)?;
        drop(db);
        let id = path.file_name().unwrap().to_string_lossy().into_owned();
        fs::create_dir(dir.0.join("backups"))?;
        fs::copy(&path, dir.0.join("backups").join(&id))?;
        let preview = restore_preview(&dir.0, &id)?;
        // 无 WAL 时 pagerOpenWalIfPresent 不打开 WAL pager，也不读取/重建孤立 SHM。
        let incompatible = Connection::open(dir.0.join("data.db"))?;
        incompatible.execute_batch(
            "CREATE TABLE foreign_data(value TEXT); INSERT INTO foreign_data VALUES('original');
             PRAGMA application_id=1; PRAGMA user_version=1;",
        )?;
        let mode: String = incompatible.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        assert_eq!(mode, "delete");
        let check: String =
            incompatible.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        assert_eq!(check, "ok");
        drop(incompatible);
        let original_main = fs::read(dir.0.join("data.db"))?;
        assert_eq!(&original_main[18..20], &[1, 1], "rollback journal header");
        for suffix in ["data.db-wal", "data.db-shm", "data.db-journal"] {
            assert!(
                !dir.0.join(suffix).exists(),
                "unexpected sidecar before fixture: {suffix}"
            );
        }
        assert!(!current_is_healthy(&dir.0)?);
        assert!(
            !dir.0.join("data.db-shm").exists(),
            "bare DELETE check created SHM"
        );
        for (name, bytes) in ORIGINAL_SIDECARS {
            fs::write(dir.0.join(name), bytes)?;
        }
        assert!(!current_is_healthy(&dir.0)?);
        assert_eq!(fs::read(dir.0.join("data.db"))?, original_main);
        for (name, bytes) in ORIGINAL_SIDECARS {
            assert_eq!(fs::read(dir.0.join(name))?, bytes, "{name}");
        }
        assert!(!dir.0.join("data.db-wal").exists());
        assert!(!dir.0.join("data.db-journal").exists());
        Ok((dir, id, preview, original_main))
    }

    #[test]
    fn restore_quarantine_fixture_uses_bundled_readonly_without_wal_side_effects() -> Result<()> {
        let (dir, _, _, original_main) = incompatible_restore_fixture()?;
        // 再次执行与 restore_apply 相同的真实检查，证明不是只在首次读取时碰巧稳定。
        assert!(!current_is_healthy(&dir.0)?);
        assert_eq!(fs::read(dir.0.join("data.db"))?, original_main);
        assert_eq!(fs::read(dir.0.join("data.db-shm"))?, ORIGINAL_SIDECARS[0].1);
        assert!(!dir.0.join("data.db-wal").exists());
        assert!(!dir.0.join("data.db-journal").exists());

        // 独立对照使用相同的 bundled SQLite，定位旧夹具 SHM 是在哪一步出现的。
        let wal_probe = Sandbox::new();
        fs::write(wal_probe.0.join("data.db"), &original_main)?;
        assert!(!current_is_healthy(&wal_probe.0)?);
        assert!(!wal_probe.0.join("data.db-shm").exists());
        fs::write(wal_probe.0.join("data.db-wal"), b"original wal bytes")?;
        assert!(!wal_probe.0.join("data.db-shm").exists());
        assert!(!current_is_healthy(&wal_probe.0)?);
        assert!(
            wal_probe.0.join("data.db-shm").is_file(),
            "WAL read must explain SHM creation"
        );
        assert_eq!(fs::read(wal_probe.0.join("data.db"))?, original_main);
        Ok(())
    }

    fn assert_originals_restored(
        dir: &Path,
        ops: &FaultQuarantineOps,
        original_main: &[u8],
    ) -> Result<()> {
        assert_eq!(fs::read(dir.join("data.db"))?, original_main);
        for (name, bytes) in ORIGINAL_SIDECARS {
            assert_eq!(fs::read(dir.join(name))?, bytes, "{name}");
        }
        assert!(!ops.moves[0].1.parent().unwrap().exists());
        Ok(())
    }

    #[test]
    fn restore_quarantine_metadata_failure_rolls_back_prior_moves() -> Result<()> {
        for (failure, reason) in [
            (QuarantineFailure::Exists, "injected exists failure"),
            (QuarantineFailure::Metadata, "injected metadata failure"),
        ] {
            let (dir, id, preview, original_main) = incompatible_restore_fixture()?;
            let mut ops = FaultQuarantineOps::new(&dir.0, failure);
            let error = restore_apply_with_ops(&dir.0, &id, &preview, &mut ops).unwrap_err();
            assert!(format!("{error:#}").contains(reason));
            assert_eq!(ops.moves.len(), 2);
            assert_eq!(
                ops.moves[1],
                (ops.moves[0].1.clone(), ops.moves[0].0.clone())
            );
            assert_originals_restored(&dir.0, &ops, &original_main)?;
        }
        Ok(())
    }

    #[test]
    fn restore_quarantine_file_type_failure_rolls_back_prior_moves() -> Result<()> {
        let (dir, id, preview, original_main) = incompatible_restore_fixture()?;
        let mut ops = FaultQuarantineOps::new(&dir.0, QuarantineFailure::FileType);
        let error = restore_apply_with_ops(&dir.0, &id, &preview, &mut ops).unwrap_err();
        assert!(format!("{error:#}").contains("不是独立普通文件"));
        assert_eq!(ops.moves.len(), 2);
        assert_originals_restored(&dir.0, &ops, &original_main)
    }

    #[test]
    fn restore_quarantine_move_failure_rolls_back_in_reverse_order() -> Result<()> {
        let (dir, id, preview, original_main) = incompatible_restore_fixture()?;
        let mut ops = FaultQuarantineOps::new(&dir.0, QuarantineFailure::Move);
        let error = restore_apply_with_ops(&dir.0, &id, &preview, &mut ops).unwrap_err();
        assert!(format!("{error:#}").contains("injected quarantine move failure"));
        assert_eq!(ops.moves.len(), 3);
        assert_eq!(
            ops.moves[2],
            (ops.moves[0].1.clone(), ops.moves[0].0.clone())
        );
        assert_originals_restored(&dir.0, &ops, &original_main)
    }

    #[test]
    fn restore_quarantine_rollback_failure_reports_retained_paths() -> Result<()> {
        let (dir, id, preview, original_main) = incompatible_restore_fixture()?;
        let mut ops = FaultQuarantineOps::new(&dir.0, QuarantineFailure::Install);
        ops.rollback_failure = true;
        let error = restore_apply_with_ops(&dir.0, &id, &preview, &mut ops).unwrap_err();
        let message = format!("{error:#}");
        let quarantine = ops.moves[0].1.parent().unwrap();
        for text in [
            "injected install failure",
            "injected rollback move failure",
            "未还原文件",
        ] {
            assert!(message.contains(text), "{message}");
        }
        assert!(message.contains(&quarantine.display().to_string()));
        assert!(message.contains(&quarantine.join("data.db-shm").display().to_string()));
        assert_eq!(
            fs::read(quarantine.join("data.db-shm"))?,
            ORIGINAL_SIDECARS[0].1
        );
        assert!(!dir.0.join("data.db-shm").exists());
        assert_eq!(fs::read(dir.0.join("data.db"))?, original_main);
        assert_eq!(
            ops.moves.len(),
            5,
            "rollback must continue after one reverse move fails"
        );
        Ok(())
    }

    #[test]
    fn restore_quarantine_rollback_never_overwrites_concurrent_file() -> Result<()> {
        let (dir, id, preview, original_main) = incompatible_restore_fixture()?;
        let mut ops = FaultQuarantineOps::new(&dir.0, QuarantineFailure::Install);
        ops.rollback_collision = true;
        let error = restore_apply_with_ops(&dir.0, &id, &preview, &mut ops).unwrap_err();
        let quarantine = ops.moves[0].1.parent().unwrap();
        let message = format!("{error:#}");
        assert!(message.contains("injected install failure"));
        assert!(message.contains(&quarantine.join("data.db").display().to_string()));
        assert_eq!(fs::read(dir.0.join("data.db"))?, b"concurrent main file");
        assert_eq!(fs::read(quarantine.join("data.db"))?, original_main);
        for (name, bytes) in ORIGINAL_SIDECARS {
            assert_eq!(fs::read(dir.0.join(name))?, bytes);
        }
        Ok(())
    }

    #[test]
    fn restore_quarantine_install_failure_restores_all_original_files() -> Result<()> {
        let (dir, id, preview, original_main) = incompatible_restore_fixture()?;
        let mut ops = FaultQuarantineOps::new(&dir.0, QuarantineFailure::Install);
        let error = restore_apply_with_ops(&dir.0, &id, &preview, &mut ops).unwrap_err();
        assert!(format!("{error:#}").contains("injected install failure"));
        assert_eq!(ops.moves.len(), 5);
        for (forward, reverse) in [(1, 3), (0, 4)] {
            assert_eq!(
                ops.moves[reverse],
                (ops.moves[forward].1.clone(), ops.moves[forward].0.clone())
            );
        }
        assert_originals_restored(&dir.0, &ops, &original_main)
    }

    #[test]
    fn restore_quarantine_success_preserves_original_bytes_and_source_backup() -> Result<()> {
        let (dir, id, preview, original_main) = incompatible_restore_fixture()?;
        let backup_path = dir.0.join("backups").join(&id);
        let bytes = fs::read(&backup_path)?;
        let mut ops = FaultQuarantineOps::new(&dir.0, QuarantineFailure::None);
        assert_eq!(
            restore_apply_with_ops(&dir.0, &id, &preview, &mut ops)?,
            preview
        );
        assert_eq!(
            ops.moves.len(),
            3,
            "must isolate main/SHM before installing"
        );
        let quarantine = ops.moves[0].1.parent().unwrap();
        assert_eq!(fs::read(quarantine.join("data.db"))?, original_main);
        for (name, original) in ORIGINAL_SIDECARS {
            assert_eq!(fs::read(quarantine.join(name))?, original);
        }
        assert_eq!(fs::read(backup_path)?, bytes);
        let db = read_only(&dir.0)?;
        let name: String = db.query_row("SELECT name FROM rooms", [], |row| row.get(0))?;
        assert_eq!(name, "saved");
        Ok(())
    }

    #[test]
    fn restore_apply_revalidates_preview_and_keeps_rollback_snapshot() -> Result<()> {
        let dir = Sandbox::new();
        let db = open(&dir.0)?;
        db.execute_batch("INSERT INTO rooms VALUES('1','2','old','room')")?;
        let backup_path = backup(&dir.0)?;
        db.execute_batch("UPDATE rooms SET name='current'")?;
        drop(db);

        let id = backup_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let preview = restore_preview(&dir.0, &id)?;
        let applied = restore_apply(&dir.0, &id, &preview)?;
        assert_eq!(applied, preview);
        let current = open(&dir.0)?;
        let name: String = current.query_row("SELECT name FROM rooms", [], |row| row.get(0))?;
        assert_eq!(name, "old");
        drop(current);

        let rollback = fs::read_dir(dir.0.join("backups"))?
            .filter_map(io::Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("data-") && path != &backup_path)
            })
            .context("未生成旧库回滚副本")?;
        assert!(valid_copy(&rollback)?);
        let saved = Connection::open_with_flags(rollback, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let saved_name: String = saved.query_row("SELECT name FROM rooms", [], |row| row.get(0))?;
        assert_eq!(saved_name, "current");
        Ok(())
    }

    #[test]
    fn restore_preview_refuses_sidecars_and_apply_rejects_stale_confirmation() -> Result<()> {
        let dir = Sandbox::new();
        let db = open(&dir.0)?;
        let backup_path = backup(&dir.0)?;
        let id = backup_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let preview = restore_preview(&dir.0, &id)?;
        let sidecar = backup_path.with_extension("db-wal");
        fs::write(&sidecar, b"unexpected")?;
        assert!(restore_preview(&dir.0, &id).is_err());
        fs::remove_file(sidecar)?;
        drop(db);

        fs::OpenOptions::new()
            .append(true)
            .open(&backup_path)?
            .write_all(b"changed")?;
        assert!(restore_apply(&dir.0, &id, &preview).is_err());
        let current = open(&dir.0)?;
        let count: i64 = current.query_row("SELECT count(*) FROM rooms", [], |row| row.get(0))?;
        assert_eq!(count, 0);
        Ok(())
    }

    #[test]
    fn restore_recovers_missing_or_damaged_database_without_discarding_it() -> Result<()> {
        let dir = Sandbox::new();
        let db = open(&dir.0)?;
        db.execute_batch("INSERT INTO rooms VALUES('1','2','old','room')")?;
        let backup_path = backup(&dir.0)?;
        db.execute_batch("UPDATE rooms SET name='new'")?;
        drop(db);
        let id = backup_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let preview = restore_preview(&dir.0, &id)?;

        fs::write(dir.0.join("data.db"), b"not a sqlite database").context("write damaged main")?;
        fs::write(dir.0.join("data.db-wal"), b"original wal bytes")
            .context("write original wal")?;
        fs::write(dir.0.join("data.db-shm"), b"original shm bytes")
            .context("write original shm")?;
        restore_apply(&dir.0, &id, &preview).context("restore damaged database")?;
        let quarantined = fs::read_dir(dir.0.join("backups"))?
            .filter_map(io::Result::ok)
            .map(|item| item.path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("pre-restore-"))
            })
            .context("损坏的原数据库及其日志未隔离保留")?;
        assert_eq!(
            fs::read(quarantined.join("data.db")).context("read quarantined main")?,
            b"not a sqlite database"
        );
        assert_eq!(
            fs::read(quarantined.join("data.db-wal")).context("read quarantined wal")?,
            b"original wal bytes"
        );
        // SQLite 的 -shm 是临时共享内存索引；只读检查可能重建它，不能与主库和 WAL 的字节保真混淆。
        assert!(quarantined.join("data.db-shm").is_file());
        let current = open(&dir.0).context("open restored database")?;
        let name: String = current.query_row("SELECT name FROM rooms", [], |row| row.get(0))?;
        assert_eq!(name, "old");
        drop(current);

        for suffix in ["data.db", "data.db-wal", "data.db-shm", "data.db-journal"] {
            let target = dir.0.join(suffix);
            if exists(&target)? {
                fs::remove_file(&target)
                    .with_context(|| format!("remove target {}", target.display()))?;
            }
        }
        let quarantines_before = fs::read_dir(dir.0.join("backups"))?
            .filter_map(io::Result::ok)
            .filter(|item| {
                item.file_name()
                    .to_string_lossy()
                    .starts_with("pre-restore-")
            })
            .count();
        restore_apply(&dir.0, &id, &preview).context("restore missing database")?;
        let current = open(&dir.0).context("open restored missing database")?;
        let name: String = current.query_row("SELECT name FROM rooms", [], |row| row.get(0))?;
        assert_eq!(name, "old");
        let quarantines_after = fs::read_dir(dir.0.join("backups"))?
            .filter_map(io::Result::ok)
            .filter(|item| {
                item.file_name()
                    .to_string_lossy()
                    .starts_with("pre-restore-")
            })
            .count();
        assert_eq!(quarantines_after, quarantines_before);
        Ok(())
    }
}
