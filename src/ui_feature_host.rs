//! 主窗口私有的跨功能协调层。叶模块只有专用命令，不能获得 LotteryApp 的可变访问。
use super::view::{
    claims,
    import::{self, Action, Import},
};
use super::{
    data_reads, DailyBackup, DataDirectoryGate, FeedbackKind, LedgerRestore, LotteryApp,
    Preferences, RestoreDialogState,
};
use crate::{database::backups::RestoreBackup, ledger::Record, model::Config, store};
use anyhow::{ensure, Result};
use gpui_kit::{component::WindowExt as _, App, AppContext, Context, WeakEntity, Window};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

const BACKUP_DATE_CHECK: Duration = Duration::from_secs(60);
const BACKUP_RETRY: Duration = Duration::from_secs(5 * 60);

#[derive(Clone)]
pub(super) struct ClaimsHost {
    owner: WeakEntity<LotteryApp>,
}

impl ClaimsHost {
    pub(super) fn new(owner: WeakEntity<LotteryApp>) -> Self {
        Self { owner }
    }

    pub(super) fn begin_read(&self, cx: &mut App) -> Option<data_reads::Lease> {
        self.owner
            .update(cx, |ui, cx| ui.begin_data_read(cx, ui.claim_saving))
            .ok()
            .flatten()
    }

    pub(super) fn try_begin_save(&self, cx: &mut App) -> bool {
        self.owner
            .update(cx, |ui, cx| {
                let gate = ui.data_directory_gate(cx);
                if ui.preview || ui.exiting || gate.restore_pending_or_busy() || gate.claim_save {
                    return false;
                }
                ui.claim_saving = true;
                cx.notify();
                true
            })
            .unwrap_or(false)
    }

    // 先释放主窗口标记，再查看弹窗是否存在；窗口销毁不能使退出/恢复永久等待。
    pub(super) fn finish_save<C: AppContext>(
        &self,
        panel_alive: bool,
        result: &Result<()>,
        cx: &mut C,
    ) {
        let _ = self.owner.update(cx, |ui, cx| {
            release_claim_save_marker(&mut ui.claim_saving);
            if let (false, Err(err)) = (panel_alive, result) {
                ui.report(Err(anyhow::anyhow!("中奖跟进保存失败：{err}")), "", cx);
            } else {
                cx.notify();
            }
        });
    }
}

#[derive(Clone)]
pub(super) struct ImportHost {
    owner: WeakEntity<LotteryApp>,
}

impl ImportHost {
    pub(super) fn commit_import(
        &self,
        plan: &Import,
        action: Action,
        window: &mut Window,
        cx: &mut App,
    ) {
        let _ = self.owner.update(cx, |ui, cx| {
            // 点击时读取真实状态，预览快照只用于差异展示与配置版本复核。
            let result = (|| -> Result<&'static str> {
                let next = ui.import_candidate(plan, action, cx)?;
                if plan.draft.is_some() {
                    let changed = next != ui.config;
                    if changed {
                        ui.persist(next, window, cx)?;
                    }
                    ui.sync_editors(window, cx);
                    return Ok(if changed {
                        plan.warning.unwrap_or("JSON 配置已应用，请核对参与设置")
                    } else {
                        "配置未变，已整理 JSON 草稿"
                    });
                }
                ui.persist(next, window, cx)?;
                ui.resume_at = None;
                ui.sync_editors(window, cx);
                Ok(match action {
                    Action::MergeRooms => "已合并房间，保留本机提醒和设置",
                    Action::Replace => plan
                        .warning
                        .unwrap_or("已替换配置，请核对参与设置后手动启动监控"),
                })
            })();
            match result {
                Ok(message) => {
                    window.close_dialog(cx);
                    ui.report(Ok(()), message, cx);
                    if plan.draft.as_ref().is_some_and(|d| d.exit_after) {
                        ui.request_exit(cx);
                    }
                }
                Err(err) if plan.draft.is_some() => {
                    window.close_dialog(cx);
                    ui.report(Err(err), "", cx);
                }
                Err(err) => ui.report(Err(err), "导入失败，预览仍保留；请修正后重试或取消", cx),
            }
        });
    }
}

#[derive(Clone, Default)]
pub(super) struct RestoreView {
    pub preview: Option<RestoreBackup>,
    pub previewing: bool,
    pub waiting: bool,
    pub applying: bool,
    pub done: bool,
    pub error: Option<String>,
}

pub(super) type RestoreDialogHandle = Rc<RefCell<RestoreDialogState>>;

#[derive(Clone, Default)]
pub(super) struct BackupsPageView {
    pub daily_enabled: bool,
    pub daily_toggle_disabled: bool,
    pub daily_label: String,
    pub daily_failed: bool,
    pub restore_backups: Vec<RestoreBackup>,
    pub restore_list_busy: bool,
    pub restore_list_error: Option<String>,
    pub restore_controls_disabled: bool,
}

#[derive(Clone)]
pub(super) struct BackupsHost {
    owner: WeakEntity<LotteryApp>,
}

impl BackupsHost {
    pub(super) fn new(owner: WeakEntity<LotteryApp>) -> Self {
        Self { owner }
    }

    pub(super) fn reload(&self, cx: &mut App) {
        let _ = self.owner.update(cx, |ui, cx| reload_restores(ui, cx));
    }

    pub(super) fn preview(&self, id: String, window: &mut Window, cx: &mut App) {
        let host = self.clone();
        let _ = self
            .owner
            .update(cx, |ui, cx| preview_restore(ui, id, window, cx, host));
    }

    pub(super) fn confirm(&self, cx: &mut App) {
        let _ = self.owner.update(cx, confirm_restore);
    }

    pub(super) fn close_dialog(&self, window: &mut Window, cx: &mut App) {
        let _ = self.owner.update(cx, |ui, cx| {
            let mut state = ui.restore_dialog.borrow_mut();
            if state.waiting || state.applying {
                return;
            }
            invalidate_restore_preview(&mut state);
            drop(state);
            window.close_dialog(cx);
        });
    }
}

pub(super) fn preview_restore(
    ui: &mut LotteryApp,
    id: String,
    window: &mut Window,
    cx: &mut Context<LotteryApp>,
    host: BackupsHost,
) {
    if ui.preview
        || ui.exiting
        || ui.data_directory_gate(cx).restore_pending_or_busy()
        || !ui.restore_backups.iter().any(|backup| backup.id == id)
    {
        return;
    }
    let generation = begin_restore_preview(&mut ui.restore_dialog.borrow_mut(), id.clone());
    super::view::backups::open_restore_dialog(host, ui.restore_dialog.clone(), window, cx);
    let task_id = id.clone();
    let callback_id = id.clone();
    let task = cx
        .background_executor()
        .spawn(async move { crate::database::backups::restore_preview(&store::dir(), &task_id) });
    cx.spawn(async move |weak, cx| {
        let result = task.await;
        let _ = weak.update(cx, |ui, cx| {
            let mut dialog = ui.restore_dialog.borrow_mut();
            if !restore_preview_is_current(&dialog, generation, &callback_id) {
                return;
            }
            dialog.previewing = false;
            let failure = match result {
                Ok(preview) => {
                    dialog.preview = Some(preview);
                    None
                }
                Err(error) => {
                    let message = restore_failure(
                        "复核所选备份",
                        &error,
                        "请关闭窗口后重新检查副本，或选择其他备份再试。",
                    );
                    dialog.error = Some(message.clone());
                    Some(message)
                }
            };
            drop(dialog);
            if let Some(message) = failure {
                ui.shared.lock().unwrap().log(message);
            }
            cx.notify();
        });
    })
    .detach();
}

// The dialog closure is evaluated outside LotteryApp's mutable update stack.
// It reads this shared state directly and never re-enters the owner Entity.
pub(super) fn restore_dialog_view(state: &RestoreDialogHandle) -> RestoreView {
    let state = state.borrow();
    RestoreView {
        preview: state.preview.clone(),
        previewing: state.previewing,
        waiting: state.waiting,
        applying: state.applying,
        done: state.done,
        error: state.error.clone(),
    }
}

pub(super) fn confirm_restore(ui: &mut LotteryApp, cx: &mut Context<LotteryApp>) {
    if ui.data_directory_gate(cx).restore_pending_or_busy() || ui.exiting {
        return;
    }
    let mut dialog = ui.restore_dialog.borrow_mut();
    if dialog.preview.is_none() || dialog.previewing || dialog.done || dialog.error.is_some() {
        return;
    }
    dialog.waiting = true;
    drop(dialog);
    ui.set_restore_busy(true, cx);
    ui.restore = LedgerRestore::StayPaused;
    ui.resume_at = None;
    if let Some(runner) = &ui.runner {
        runner.stop();
        ui.stopping = true;
    }
    ui.medal_panel.update(cx, |panel, cx| panel.stop(cx));
    ui.footer.show(
        FeedbackKind::Waiting,
        "正在安全准备恢复，确认窗口将保持打开…",
        Instant::now(),
    );
    cx.notify();
}

pub(super) fn backups_page_view(ui: &LotteryApp, cx: &App) -> BackupsPageView {
    BackupsPageView {
        daily_enabled: ui.ui_preferences.daily_backup,
        daily_toggle_disabled: ui.preview
            || ui.exiting
            || ui.data_directory_gate(cx).backup_controls_blocked(),
        daily_label: ui.daily_backup.label(),
        daily_failed: matches!(ui.daily_backup, super::DailyBackup::Failed { .. }),
        restore_backups: ui.restore_backups.clone(),
        restore_list_busy: ui.restore_list_busy,
        restore_list_error: ui.restore_list_error.clone(),
        restore_controls_disabled: ui.preview
            || ui.exiting
            || ui.data_directory_gate(cx).restore_pending_or_busy(),
    }
}

// Navigation already has a mutable LotteryApp borrow; its callsite must not
// re-enter owner.update. Keep the host wrapper for ordinary UI entry points.
pub(super) fn reload_restores(ui: &mut LotteryApp, cx: &mut Context<LotteryApp>) {
    if ui.preview || ui.exiting || ui.data_directory_gate(cx).restore_busy() || ui.restore_list_busy
    {
        return;
    }
    ui.restore_list_busy = true;
    ui.restore_list_error = None;
    let task = cx
        .background_executor()
        .spawn(async move { crate::database::backups::restore_list(&store::dir()) });
    cx.spawn(async move |weak, cx| {
        let result = task.await;
        let _ = weak.update(cx, |ui, cx| {
            ui.restore_list_busy = false;
            match result {
                Ok(backups) => ui.restore_backups = backups,
                Err(error) => {
                    let message = restore_failure(
                        "读取备份列表",
                        &error,
                        "备份列表暂不可用；请检查数据目录和备份文件夹的访问权限后重试。",
                    );
                    ui.shared.lock().unwrap().log(message.clone());
                    ui.restore_list_error = Some(message);
                }
            }
            cx.notify();
        });
    })
    .detach();
    cx.notify();
}

// Callers already inside LotteryApp::tick or a GPUI listener must use these
// helpers directly; re-entering WeakEntity::update triggers GPUI's update guard.
pub(super) fn toggle_daily_backup(
    ui: &mut LotteryApp,
    enabled: bool,
    cx: &mut Context<LotteryApp>,
) {
    if !daily_backup_toggle_should_apply(
        ui.preview,
        ui.exiting,
        ui.data_directory_gate(cx),
        ui.ui_preferences.daily_backup,
        enabled,
    ) {
        return;
    }
    let result = save_daily_backup(&mut ui.ui_preferences, enabled, |preferences| {
        preferences.save(&store::dir())
    });
    if let Err(error) = result {
        ui.report(
            Err(error.context("每日备份设置未保存，已保留原设置")),
            "",
            cx,
        );
        return;
    }
    ui.preference_write = Default::default();
    ui.daily_backup = DailyBackup::Pending;
    check_daily_backup(ui, Instant::now(), cx);
    cx.notify();
}

fn daily_backup_toggle_should_apply(
    preview: bool,
    exiting: bool,
    gate: DataDirectoryGate,
    current: bool,
    enabled: bool,
) -> bool {
    !preview && !exiting && !gate.backup_controls_blocked() && current != enabled
}

pub(super) fn tick_restore(ui: &mut LotteryApp, window: &mut Window, cx: &mut Context<LotteryApp>) {
    if !ui.restore_busy || ui.restore_reloading {
        return;
    }
    let dialog = ui.restore_dialog.borrow();
    if !dialog.waiting || dialog.applying {
        return;
    }
    let id = dialog.id.clone();
    let Some(expected_preview) = dialog.preview.clone() else {
        return;
    };
    drop(dialog);
    if ui.data_directory_gate(cx).blocks_restore() {
        return;
    }
    ui.restore_dialog.borrow_mut().applying = true;
    ui.restore_dialog.borrow_mut().waiting = false;
    drop(ui.recovered.take());
    ui.history_reader = Default::default();
    ui.clear_history();
    ui.last_records_revision = u64::MAX;
    ui.last_record_page = None;
    ui.record_snapshot = None;
    ui.restore = LedgerRestore::StayPaused;
    let task = cx.background_executor().spawn(async move {
        crate::database::backups::restore_apply(&store::dir(), &id, &expected_preview)
    });
    let weak = cx.weak_entity();
    window.spawn(cx, async move |cx| {
        let result = task.await;
        let _ = cx.update(|window, cx| weak.update(cx, |ui, cx| match result {
            Ok(_) => {
                let room_opener = crate::room_open::RoomOpener::from_config(&ui.config);
                let reset = ui.medal_panel.update(cx, |panel, cx| {
                    panel.reset_with_preferences(&ui.ui_preferences, room_opener, window, cx)
                });
                if let Err(error) = reset {
                    let message = restore_failure("备份已替换，但重置勋章状态", &error,
                        "监控保持暂停。请重启程序后复核勋章墙与本地数据；在此之前不要再次恢复或改动数据目录。");
                    ui.shared.lock().unwrap().log(message.clone());
                    let mut dialog = ui.restore_dialog.borrow_mut();
                    dialog.error = Some(message); dialog.applying = false; dialog.done = true;
                    drop(dialog);
                    ui.set_restore_busy(false, cx); ui.restore = LedgerRestore::Done; ui.restore_reloading = false;
                    cx.notify();
                    return;
                }
                ui.restore_reloading = true;
                ui.restore_ledger(cx);
            }
            Err(error) => {
                let message = restore_failure("恢复数据库", &error,
                    "监控保持暂停。请保持数据目录和所选备份不变，按上述原因处理后重新检查备份并重试。");
                ui.shared.lock().unwrap().log(message.clone());
                let mut dialog = ui.restore_dialog.borrow_mut();
                dialog.error = Some(message); dialog.applying = false;
                drop(dialog);
                ui.set_restore_busy(false, cx); ui.restore = LedgerRestore::Done;
                ui.footer.show(FeedbackKind::Error, "数据库恢复失败，监控保持暂停", Instant::now());
                cx.notify();
            }
        }));
    }).detach();
    ui.footer.show(
        FeedbackKind::Waiting,
        "正在恢复并重新载入本机账本…",
        Instant::now(),
    );
    cx.notify();
}

pub(super) fn tick_daily(ui: &mut LotteryApp, now: Instant, cx: &mut Context<LotteryApp>) {
    check_daily_backup(ui, now, cx);
}

fn begin_restore_preview(state: &mut RestoreDialogState, id: String) -> u64 {
    let generation = state.preview_generation.wrapping_add(1);
    *state = RestoreDialogState {
        id,
        preview_generation: generation,
        previewing: true,
        ..Default::default()
    };
    generation
}

fn invalidate_restore_preview(state: &mut RestoreDialogState) {
    let generation = state.preview_generation.wrapping_add(1);
    *state = RestoreDialogState {
        preview_generation: generation,
        ..Default::default()
    };
}

fn restore_preview_is_current(state: &RestoreDialogState, generation: u64, id: &str) -> bool {
    state.preview_generation == generation && state.id == id && state.previewing
}

impl DailyBackup {
    fn due(
        &mut self,
        now: Instant,
        today: impl FnOnce() -> Result<jiff::civil::Date>,
    ) -> Result<Option<jiff::civil::Date>> {
        match self {
            Self::Working => return Ok(None),
            Self::Failed { retry_at } if now < *retry_at => return Ok(None),
            Self::Done { check_at, .. } if now < *check_at => return Ok(None),
            _ => {}
        }
        let today = today()?;
        if let Self::Done { day, check_at, .. } = self {
            if *day == today {
                *check_at = now + BACKUP_DATE_CHECK;
                return Ok(None);
            }
        }
        *self = Self::Working;
        Ok(Some(today))
    }

    pub(super) fn label(&self) -> String {
        match self {
            Self::Pending => "等待检查今日备份".into(),
            Self::Working => "正在检查并备份数据库…".into(),
            Self::Done { day, created, .. } => format!(
                "{day} · {}",
                if *created {
                    "已创建并校验"
                } else {
                    "已有备份，校验通过"
                }
            ),
            Self::Failed { .. } => {
                "每日备份失败，将每 5 分钟重试。请检查磁盘空间和备份目录。".into()
            }
        }
    }
}

fn save_daily_backup(
    preferences: &mut Preferences,
    enabled: bool,
    save: impl FnOnce(&Preferences) -> Result<()>,
) -> Result<()> {
    let mut next = preferences.clone();
    next.daily_backup = enabled;
    save(&next)?;
    *preferences = next;
    Ok(())
}

fn release_claim_save_marker(claim_saving: &mut bool) -> bool {
    std::mem::replace(claim_saving, false)
}

fn check_daily_backup(ui: &mut LotteryApp, now: Instant, cx: &mut Context<LotteryApp>) {
    if (!ui.ui_preferences.daily_backup && !ui.webdav.automatic())
        || ui.preview
        || ui.exiting
        || ui.data_directory_gate(cx).backup_controls_blocked()
    {
        return;
    }
    let options = match ui.backup_sync.options() {
        Ok(options) => options,
        Err(error) => return daily_backup_failed(ui, error, cx),
    };
    let day = match ui
        .daily_backup
        .due(now, || Ok(crate::model::local_time()[..10].parse()?))
    {
        Ok(Some(day)) => day,
        Ok(None) => return,
        Err(error) => return daily_backup_failed(ui, error, cx),
    };
    ui.backup_busy = true;
    cx.notify();
    let task = cx.background_executor().spawn(async move {
        let dir = store::dir();
        let created = crate::database::backups::daily(&dir, day)?;
        let loaded = crate::backup_bundle::capture(&dir, &options)?;
        crate::backup_bundle::write(&dir, &loaded)?;
        Ok::<_, anyhow::Error>(created)
    });
    cx.spawn(async move |weak, cx| {
        let result = task.await;
        let _ = weak.update(cx, |ui, cx| {
            ui.backup_busy = false;
            match result {
                Ok(created) => {
                    ui.daily_backup = DailyBackup::Done {
                        day,
                        created,
                        check_at: Instant::now() + BACKUP_DATE_CHECK,
                    };
                    cx.notify();
                }
                Err(error) => daily_backup_failed(ui, error, cx),
            }
        });
    })
    .detach();
}

fn daily_backup_failed(ui: &mut LotteryApp, error: anyhow::Error, cx: &mut Context<LotteryApp>) {
    ui.daily_backup = DailyBackup::Failed {
        retry_at: Instant::now() + BACKUP_RETRY,
    };
    if !ui.exiting {
        ui.report(Err(error.context("每日备份失败，5 分钟后自动重试")), "", cx);
    }
}

// 只拼阶段、错误链和调用方给出的操作说明，不加入备份内容或其他界面状态。
pub(super) fn restore_failure(stage: &str, error: &anyhow::Error, guidance: &str) -> String {
    format!("{stage}失败：{error:#}\n{guidance}")
}

impl LotteryApp {
    pub(super) fn show_claims(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_claims(None, window, cx);
    }

    pub(super) fn show_claim_for(
        &self,
        record: &Record,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::database::claims::eligible(record) {
            self.open_claims(Some(record.clone()), window, cx);
        }
    }

    fn open_claims(&self, direct: Option<Record>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lease) = self.begin_data_read(cx, self.claim_saving) else {
            return;
        };
        claims::open(direct, ClaimsHost::new(cx.weak_entity()), lease, window, cx);
    }

    pub(super) fn preview_import(
        &mut self,
        next: Config,
        warning: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        import::preview(
            self.config.clone(),
            next,
            warning,
            None,
            ImportHost {
                owner: cx.weak_entity(),
            },
            window,
            cx,
        );
    }

    pub(super) fn preview_json_import(
        &mut self,
        next: Config,
        warning: Option<&'static str>,
        text: String,
        exit_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        import::preview(
            self.config.clone(),
            next,
            warning,
            Some(import::JsonDraft { text, exit_after }),
            ImportHost {
                owner: cx.weak_entity(),
            },
            window,
            cx,
        );
    }

    fn import_candidate(&self, plan: &Import, action: Action, cx: &App) -> Result<Config> {
        if plan.draft.is_some() {
            ensure!(
                matches!(action, Action::Replace),
                "高级 JSON 不支持合并房间"
            );
            ensure!(
                !self.stopping && !self.exiting && !self.restore_busy,
                "当前操作尚未结束，请稍候"
            );
            ensure!(!self.dirty, "设置表单有未保存修改，请先保存或放弃修改");
            return plan.checked_json(
                &self.config,
                &self.json_input.read(cx).value(),
                self.runner.is_some(),
            );
        }
        ensure_import_ready(
            self.stopping,
            self.exiting,
            self.runner.is_some(),
            self.medal_panel.read(cx).busy(),
            self.dirty,
            self.json_dirty,
        )?;
        plan.candidate(&self.config, action)
    }
}

fn ensure_import_ready(
    stopping: bool,
    exiting: bool,
    runner_active: bool,
    medal_busy: bool,
    dirty: bool,
    json_dirty: bool,
) -> Result<()> {
    ensure!(
        !stopping && !exiting && !runner_active,
        "请先暂停监控并等待停止"
    );
    ensure!(!medal_busy, "请先结束勋章任务");
    ensure!(!dirty && !json_dirty, "请先保存或放弃未保存的设置");
    Ok(())
}

#[cfg(test)]
#[path = "ui_feature_host_tests.rs"]
mod tests;
