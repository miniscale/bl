use super::{
    begin_restore_preview, daily_backup_toggle_should_apply, ensure_import_ready,
    invalidate_restore_preview, release_claim_save_marker, restore_dialog_view, restore_failure,
    restore_preview_is_current, save_daily_backup, RestoreDialogHandle,
};
use crate::ui::{DailyBackup, DataDirectoryGate, Preferences, RestoreDialogState};
use jiff::civil::{date, Date};
use std::time::{Duration, Instant};

#[test]
fn import_commit_rechecks_runtime_and_editor_gates() {
    assert!(ensure_import_ready(false, false, false, false, false, false).is_ok());
    assert!(ensure_import_ready(true, false, false, false, false, false).is_err());
    assert!(ensure_import_ready(false, true, false, false, false, false).is_err());
    assert!(ensure_import_ready(false, false, true, false, false, false).is_err());
    assert!(ensure_import_ready(false, false, false, true, false, false).is_err());
    assert!(ensure_import_ready(false, false, false, false, true, false).is_err());
    assert!(ensure_import_ready(false, false, false, false, false, true).is_err());
}

#[test]
fn destroyed_claims_panel_releases_database_write_marker() {
    let mut claim_saving = true;
    assert!(release_claim_save_marker(&mut claim_saving));
    assert!(!claim_saving, "关闭跟进窗口后不能遗留数据库写入占用");
    assert!(!release_claim_save_marker(&mut claim_saving));
}

#[test]
fn restore_busy_gate_reserves_data_directory_through_apply_and_reload() {
    let pending = DataDirectoryGate {
        restore_pending: true,
        ..Default::default()
    };
    assert!(pending.restore_pending_or_busy());
    assert!(pending.backup_controls_blocked());
    assert!(pending.blocks_exit());
    assert!(
        !pending.blocks_restore(),
        "待执行的恢复不能把自身算成阻塞者"
    );

    let busy = DataDirectoryGate {
        restore_busy: true,
        ..Default::default()
    };
    assert!(busy.restore_pending_or_busy());
    assert!(busy.backup_controls_blocked());
    assert!(!busy.blocks_exit(), "已开始的恢复不额外扩大退出等待范围");
    assert!(!busy.blocks_restore(), "恢复应用不能把自身算成阻塞者");
}

#[test]
fn cancelled_or_replaced_restore_preview_cannot_update_the_new_dialog() {
    let mut dialog = RestoreDialogState::default();
    let old_generation = begin_restore_preview(&mut dialog, "backup-old".into());
    assert!(restore_preview_is_current(
        &dialog,
        old_generation,
        "backup-old"
    ));

    // Close the first dialog, then open a different backup before its task returns.
    invalidate_restore_preview(&mut dialog);
    let new_generation = begin_restore_preview(&mut dialog, "backup-new".into());
    assert_ne!(new_generation, old_generation);
    assert!(!restore_preview_is_current(
        &dialog,
        old_generation,
        "backup-old"
    ));
    assert!(!restore_preview_is_current(
        &dialog,
        old_generation,
        "backup-new"
    ));
    assert!(restore_preview_is_current(
        &dialog,
        new_generation,
        "backup-new"
    ));

    // A second selection also invalidates an older in-flight preview without a close.
    let replacement_generation = begin_restore_preview(&mut dialog, "backup-replacement".into());
    assert!(!restore_preview_is_current(
        &dialog,
        new_generation,
        "backup-new"
    ));
    assert!(restore_preview_is_current(
        &dialog,
        replacement_generation,
        "backup-replacement"
    ));
}

#[test]
fn restore_dialog_view_reads_latest_shared_state_without_owner_entity_access() {
    let mut initial = RestoreDialogState::default();
    begin_restore_preview(&mut initial, "backup-preview".into());
    let shared: RestoreDialogHandle = std::rc::Rc::new(std::cell::RefCell::new(initial));
    let before = restore_dialog_view(&shared);
    assert!(before.previewing);
    assert!(!before.done);

    {
        let mut state = shared.borrow_mut();
        state.previewing = false;
        state.done = true;
        state.error = Some("恢复结果已完成".into());
    }
    let after = restore_dialog_view(&shared);
    assert!(!after.previewing);
    assert!(after.done);
    assert_eq!(after.error.as_deref(), Some("恢复结果已完成"));
}

#[test]
fn daily_backup_switch_only_commits_successful_writes() {
    let mut prefs: Preferences = serde_json::from_str(r#"{"room_search":"123"}"#).unwrap();
    assert!(!prefs.daily_backup);
    for enabled in [true, false] {
        let before = prefs.clone();
        assert!(save_daily_backup(&mut prefs, enabled, |_| anyhow::bail!("disk full")).is_err());
        assert_eq!(prefs, before);
        save_daily_backup(&mut prefs, enabled, |next| {
            assert_eq!(next.daily_backup, enabled);
            assert_eq!(next.room_search, "123");
            Ok(())
        })
        .unwrap();
        assert_eq!(prefs.daily_backup, enabled);
    }
}

#[test]
fn daily_backup_toggle_semantics_cover_allowed_rejected_and_same_state() {
    let idle = DataDirectoryGate::default();
    assert!(daily_backup_toggle_should_apply(
        false, false, idle, false, true
    ));
    assert!(daily_backup_toggle_should_apply(
        false, false, idle, true, false
    ));
    assert!(!daily_backup_toggle_should_apply(
        true, false, idle, false, true
    ));
    assert!(!daily_backup_toggle_should_apply(
        false, true, idle, false, true
    ));
    assert!(!daily_backup_toggle_should_apply(
        false,
        false,
        DataDirectoryGate {
            backup: true,
            ..Default::default()
        },
        false,
        true,
    ));
    assert!(!daily_backup_toggle_should_apply(
        false, false, idle, true, true
    ));
}

#[test]
fn checks_once_per_local_day_even_when_a_valid_copy_already_exists() {
    let now = Instant::now();
    let day = date(2024, 2, 29);
    let mut state = DailyBackup::default();
    assert_eq!(
        state.due(now, || Ok::<Date, anyhow::Error>(day)).unwrap(),
        Some(day)
    );
    assert!(state
        .due(now + Duration::from_secs(5 * 60), || panic!(
            "already running"
        ))
        .unwrap()
        .is_none());
    for created in [true, false] {
        state = DailyBackup::Done {
            day,
            created,
            check_at: now + Duration::from_secs(60),
        };
        assert!(state.due(now, || panic!("too early")).unwrap().is_none());
        assert!(state
            .due(now + Duration::from_secs(60), || Ok(day))
            .unwrap()
            .is_none());
        assert!(state
            .due(now + Duration::from_secs(60), || panic!("throttled"))
            .unwrap()
            .is_none());
        let next = date(2024, 3, 1);
        assert_eq!(
            state
                .due(now + Duration::from_secs(120), || Ok(next))
                .unwrap(),
            Some(next)
        );
    }
}

#[test]
fn failure_waits_then_retries_with_current_date() {
    let now = Instant::now();
    let mut state = DailyBackup::Failed {
        retry_at: now + Duration::from_secs(5 * 60),
    };
    assert!(state
        .due(now + Duration::from_secs(60), || panic!("backing off"))
        .unwrap()
        .is_none());
    let current = date(2025, 1, 1);
    assert_eq!(
        state
            .due(now + Duration::from_secs(5 * 60), || Ok(current))
            .unwrap(),
        Some(current)
    );
}

#[test]
fn restore_failure_keeps_stage_chain_and_actionable_outcome() {
    let guidance =
        "监控保持暂停。请保持数据目录和所选备份不变，按上述原因处理后重新检查备份并重试。";
    let occupied = anyhow::anyhow!("当前数据库仍被占用，无法安全恢复");
    assert_eq!(
        restore_failure("恢复数据库", &occupied, guidance),
        format!("恢复数据库失败：当前数据库仍被占用，无法安全恢复\n{guidance}")
    );
    let replace = anyhow::Error::new(std::io::Error::other("sharing violation"))
        .context("Windows 原子替换数据库失败；原数据库及回滚副本均已保留");
    let message = restore_failure("恢复数据库", &replace, guidance);
    assert!(message.contains("Windows 原子替换数据库失败；原数据库及回滚副本均已保留"));
    assert!(message.contains("sharing violation"));
    assert!(message.ends_with(guidance));
}
