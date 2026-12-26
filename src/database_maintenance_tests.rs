//! 仅使用独立测试目录。预演前后同时核对业务数据、备份原字节及敏感文件。
use super::*;
use crate::database::tests::Sandbox;

fn row(id: u64, status: &str) -> Record {
    Record {
        uid: 7,
        room: 42,
        kind: "red".into(),
        id,
        title: "红包".into(),
        status: status.into(),
        detail: String::new(),
        end: 1,
        updated: 1,
        info: Default::default(),
    }
}

#[test]
fn cache_preview_only_counts_matching_independent_images() -> Result<()> {
    let dir = Sandbox::new();
    let digest = "0123456789abcdef0123456789abcdef";
    for folder in [
        "avatars/uid-123",
        "avatars/uid-01",
        "live-avatars",
        "prize-images",
    ] {
        fs::create_dir_all(dir.0.join(folder))?;
    }
    for path in [
        format!("avatars/uid-123/{digest}.png"),
        format!("avatars/v1-{digest}.png"),
        "avatars/uid-123/legacy.png".into(),
        "live-avatars/42-7.png".into(),
        format!("prize-images/v1-{digest}.png"),
        format!("avatars/uid-01/{digest}.png"),
        "live-avatars/42-0.png".into(),
        "prize-images/test-notification-image.png".into(),
        "prize-images/default-red-envelope.png".into(),
        "prize-images/private.png".into(),
    ] {
        fs::write(dir.0.join(path), b"abc")?;
    }
    let old = dir.0.join("avatars/uid-123/legacy.png");
    fs::File::options()
        .write(true)
        .open(&old)?
        .set_modified(UNIX_EPOCH + Duration::from_secs(86400))?;
    let private = dir.0.join("session.dpapi");
    fs::write(&private, b"private")?;
    fs::hard_link(
        &private,
        dir.0
            .join("prize-images/v1-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png"),
    )?;
    let report = images(&dir.0)?;
    assert_eq!((report.avatars.files, report.avatars.bytes), (4, 12));
    assert_eq!((report.prizes.files, report.prizes.bytes), (1, 3));
    assert_eq!((report.old.files, report.old.bytes), (1, 3));
    assert!(!report.summary().contains("private"));
    assert_eq!(fs::read(old)?, b"abc");
    assert_eq!(fs::read(private)?, b"private");
    Ok(())
}

#[test]
fn cleanup_is_bound_to_preview_and_skips_new_locked_replaced_and_linked_files() -> Result<()> {
    let dir = Sandbox::new();
    let cache = dir.0.join("live-avatars");
    fs::create_dir(&cache)?;
    let image = |n| cache.join(format!("{n}-7.png"));
    let make_old = |n| -> Result<()> {
        fs::write(image(n), b"old")?;
        fs::File::options()
            .write(true)
            .open(image(n))?
            .set_modified(UNIX_EPOCH + Duration::from_secs(86400))?;
        Ok(())
    };
    for n in 1..=4 {
        make_old(n)?;
    }
    let preview = images(&dir.0)?;
    assert_eq!(preview.count(), 4);
    fs::write(image(2), b"new")?;
    let _lock = fs::File::open(image(3))?;
    fs::hard_link(image(4), dir.0.join("protected"))?;
    make_old(5)?;
    let summary = preview.clean(&dir.0);
    assert!(summary.contains("跳过 3 项"), "{summary}");
    assert!(!image(1).exists());
    assert_eq!(fs::read(image(2))?, b"new");
    for n in 3..=5 {
        assert!(image(n).is_file());
    }
    Ok(())
}

#[test]
fn directory_plan_counts_sidecars_and_warns_about_pending_recovery_without_reading_secrets(
) -> Result<()> {
    let dir = Sandbox::new();
    for name in [
        "data.db",
        "data.db-wal",
        "logs.db-shm",
        "webdav.dpapi",
        "bundle-recovery.json",
        "backups/other.db",
        "WebLogin/session",
        "prize-images/unknown.png",
        "exports/data.db",
    ] {
        let file = dir.0.join(name);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, b"marker")?;
    }
    let _locked = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(dir.0.join("webdav.dpapi"))?;
    let report = directory(&dir.0)?;
    assert_eq!(report.total.bytes, 54);
    assert_eq!(
        (
            report.databases.files,
            report.backups.files,
            report.private.files,
            report.caches.files,
            report.other.files
        ),
        (3, 1, 2, 1, 2)
    );
    assert!(report.pending && report.summary().contains("暂勿迁移"));
    assert!(!report.summary().contains("marker"));
    assert_eq!(fs::read(dir.0.join("bundle-recovery.json"))?, b"marker");
    Ok(())
}

#[test]
fn preview_and_backup_list_reject_redirected_directories() -> Result<()> {
    let dir = Sandbox::new();
    let outside = Sandbox::new();
    fs::write(outside.0.join("daily-2025-01-01.db"), b"untouched")?;
    for name in ["backups", "avatars"] {
        if let Err(error) = std::os::windows::fs::symlink_dir(&outside.0, dir.0.join(name)) {
            if error.raw_os_error() == Some(1314) {
                return Ok(());
            }
            return Err(error.into());
        }
    }
    let report = directory(&dir.0)?;
    assert!(report.incomplete && report.total.files == 0);
    assert_eq!(images(&dir.0)?.avatars.files, 0);
    assert!(backups(&dir.0).is_err());
    assert!(directory(&dir.0.join("avatars")).is_err());
    Ok(())
}

#[test]
fn maintenance_preview_includes_committed_wal_but_applies_retention_only_to_snapshot() -> Result<()>
{
    let dir = Sandbox::new();
    let mut conn = db::open(&dir.0)?;
    db::save(
        &mut conn,
        &[row(1, "win"), row(2, "lose"), row(3, "joined")],
    )?;
    conn.execute_batch(
        "UPDATE operation_logs SET at=1; INSERT INTO medal_tasks VALUES(1,'7','task','{}')",
    )?;
    assert!(dir.0.join("data.db-wal").is_file());
    let preview = database(&dir.0, 1, 1, 172800)?;
    assert_eq!(
        (
            preview.records,
            preview.wins,
            preview.removed,
            preview.removed_logs
        ),
        (3, 1, 1, 4)
    );
    assert!(preview.summary().contains("未清理主库"));
    assert_eq!(counts(&conn)?, (3, 1, 4));
    assert!(db::lookup(&conn, 7, 42, "red", 2)?.is_some());
    drop(conn);
    let original = fs::read(dir.0.join("data.db"))?;
    let disabled = database(&dir.0, 0, 0, 172800)?;
    assert_eq!((disabled.removed, disabled.removed_logs), (0, 0));
    assert_eq!(fs::read(dir.0.join("data.db"))?, original);
    assert!(sidecars_safe(&dir.0.join("data.db"), false)?);
    assert!(!dir.0.join("backups").exists());
    Ok(())
}

#[test]
fn maintenance_preview_never_initializes_missing_or_foreign_database() -> Result<()> {
    let dir = Sandbox::new();
    assert!(database(&dir.0, 1, 1, 172800).is_err());
    assert_eq!(fs::read_dir(&dir.0)?.count(), 0);
    let path = dir.0.join("data.db");
    Connection::open(&path)?.execute_batch("CREATE TABLE other(value)")?;
    let before = fs::read(&path)?;
    assert!(database(&dir.0, 1, 1, 172800).is_err());
    assert_eq!(fs::read(&path)?, before);
    fs::write(dir.0.join("data.db-wal"), b"orphan")?;
    assert!(database(&dir.0, 1, 1, 172800).is_err());
    assert!(!dir.0.join("data.db-shm").exists());
    assert_eq!(fs::read(dir.0.join("data.db-wal"))?, b"orphan");
    Ok(())
}

#[test]
fn backup_drill_verifies_both_formats_without_opening_live_data() -> Result<()> {
    let dir = Sandbox::new();
    let mut conn = db::open(&dir.0)?;
    db::save(&mut conn, &[row(1, "win")])?;
    let backup = db::backup(&dir.0)?;
    let loaded = backup_bundle::capture(&dir.0, &backup_bundle::Options::default())?;
    let package = backup_bundle::write(&dir.0, &loaded)?;
    drop(conn);
    let original_db = fs::read(&backup)?;
    let original_bundle = fs::read(&package)?;
    let live = dir.0.join("data.db");
    let original_live = fs::read(&live)?;
    let locked = fs::File::options().read(true).share_mode(0).open(&live)?;
    fs::write(dir.0.join("config.json"), b"not a config")?;
    let list = backups(&dir.0)?;
    assert_eq!(list.len(), 2);
    for item in list {
        let report = verify_backup(&dir.0, &item)?;
        assert_eq!((report.records, report.wins), (1, 1));
        assert!(item.bytes > 0 && report.summary().contains("隔离验证通过"));
    }
    drop(locked);
    assert_eq!(fs::read(&live)?, original_live);
    assert_eq!(fs::read(&backup)?, original_db);
    assert_eq!(fs::read(package)?, original_bundle);
    assert_eq!(fs::read(dir.0.join("config.json"))?, b"not a config");
    assert_eq!(fs::read_dir(dir.0.join("backups"))?.count(), 2);
    Ok(())
}

#[test]
fn backup_drill_rejects_stale_selection_sidecars_links_and_broken_content() -> Result<()> {
    let dir = Sandbox::new();
    let folder = dir.0.join("backups");
    fs::create_dir(&folder)?;
    let path = folder.join("daily-2025-01-01.db");
    fs::write(&path, b"broken")?;
    fs::write(folder.join("bundle-1-23.blb"), b"broken")?;
    for name in [
        "data-001.db",
        "data-1.partial",
        "daily-2025-02-29.db",
        "bundle-1-01.blb",
        "bundle-2-0.blb.partial",
    ] {
        fs::write(folder.join(name), b"keep")?;
    }
    let list = backups(&dir.0)?;
    assert_eq!(list.len(), 2);
    for item in &list {
        assert!(verify_backup(&dir.0, item).is_err());
    }
    let mut selected = list
        .iter()
        .find(|item| item.id.ends_with(".db"))
        .unwrap()
        .clone();
    fs::write(path.with_extension("db-wal"), b"keep")?;
    assert!(verify_backup(&dir.0, &selected)
        .unwrap_err()
        .to_string()
        .contains("日志"));
    fs::remove_file(path.with_extension("db-wal"))?;
    fs::write(&path, b"different")?;
    assert!(verify_backup(&dir.0, &selected)
        .unwrap_err()
        .to_string()
        .contains("变化"));
    fs::hard_link(&path, folder.join("daily-2025-01-02.db"))?;
    assert_eq!(backups(&dir.0)?.len(), 1);
    selected.id = "../data-1.db".into();
    assert!(verify_backup(&dir.0, &selected).is_err());
    assert_eq!(fs::read(&path)?, b"different");
    assert!(!dir.0.join("data.db").exists());
    Ok(())
}

#[test]
fn backup_drill_rejects_unreadable_records_even_if_sqlite_is_healthy() -> Result<()> {
    let dir = Sandbox::new();
    let mut conn = db::open(&dir.0)?;
    db::save(&mut conn, &[row(1, "win")])?;
    conn.execute_batch("UPDATE lottery_records SET payload='{}'")?;
    integrity(&conn)?;
    let path = db::backup(&dir.0)?;
    let original = fs::read(&path)?;
    let selected = backups(&dir.0)?.pop().unwrap();
    assert!(verify_backup(&dir.0, &selected).is_err());
    assert_eq!(fs::read(&path)?, original);
    Ok(())
}

#[test]
fn failed_drill_removes_only_its_own_sandbox() -> Result<()> {
    let dir = Sandbox::new();
    let mut captured = None;
    let result: Result<()> = isolated(&dir.0, |path| {
        captured = Some(path.to_owned());
        fs::write(path.join("data.db"), b"scratch")?;
        anyhow::bail!("failed")
    });
    assert!(result.is_err());
    assert!(!captured.unwrap().exists());
    assert!(dir.0.is_dir());
    Ok(())
}
