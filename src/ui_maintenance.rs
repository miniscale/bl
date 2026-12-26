//! 系统维护：只有显式操作才扫描本机；所有 I/O 和副本验证都在持有读租约的后台任务中执行。
use super::view::{form_panel, form_row, row, section_heading, text, tool_title};
use super::*;
use crate::database::backups::maintenance::{self as backend, Candidate};
use crate::ui_layout::Palette;
use gpui_kit::assets::IconName;
use std::{collections::BTreeMap, path::PathBuf};

pub(super) const TAB: usize = 13;
const PAGE_SIZE: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Operation {
    Images,
    Clean,
    Database,
    List,
    Verify,
    Directory,
    Plan,
}

#[derive(Default)]
pub(super) struct Maintenance {
    running: Option<Operation>,
    images: Option<backend::ImagePreview>,
    confirm_cleanup: bool,
    reports: BTreeMap<Operation, Result<String, String>>,
    candidates: Vec<Candidate>,
    page: usize,
    selected: Option<usize>,
}

enum Output {
    Candidates(Vec<Candidate>),
    Images(backend::ImagePreview),
    Report(String),
}

impl Operation {
    fn run(
        self,
        history: u64,
        logs: u64,
        selected: Option<Candidate>,
        images: Option<backend::ImagePreview>,
        change: Option<(Option<PathBuf>, bool)>,
    ) -> Result<Output> {
        let dir = store::dir();
        let report = match self {
            Self::Images => return Ok(Output::Images(backend::images(&dir)?)),
            Self::Clean => images.context("请重新扫描")?.clean(&dir),
            Self::Database => {
                backend::database(&dir, history, logs, crate::model::now())?.summary()
            }
            Self::Directory => format!(
                "{}\n{}",
                backend::location::status()?,
                backend::directory(&dir)?.summary()
            ),
            Self::Plan => {
                let (parent, cancel) = change.context("请先选择目录操作")?;
                let note = backend::location::plan(parent, cancel)?;
                format!("{}\n{}", note, backend::location::status()?)
            }
            Self::List => return Ok(Output::Candidates(backend::backups(&dir)?)),
            Self::Verify => {
                let item = selected.context("请先选择待验证的备份")?;
                let report = backend::verify_backup(&dir, &item)?;
                format!("{}\n{}", item.id, report.summary())
            }
        };
        Ok(Output::Report(report))
    }
}

impl Maintenance {
    pub(super) fn busy(&self) -> bool {
        self.running.is_some()
    }

    fn selection(&self) -> Option<&Candidate> {
        let index = self.selected?;
        if index / PAGE_SIZE != self.page {
            return None;
        }
        self.candidates.get(index)
    }

    fn select(&mut self, page: usize, index: Option<usize>) {
        if self.running.is_some() || page > self.candidates.len().saturating_sub(1) / PAGE_SIZE {
            return;
        }
        self.page = page;
        self.selected = index.filter(|i| *i < self.candidates.len() && *i / PAGE_SIZE == page);
        self.reports.remove(&Operation::Verify);
    }

    fn start(&mut self, op: Operation) {
        self.confirm_cleanup = false;
        if matches!(op, Operation::Plan | Operation::Directory) {
            self.reports.remove(&Operation::Plan);
            self.reports.remove(&Operation::Directory);
        }
        if matches!(op, Operation::Images | Operation::Clean) {
            self.images = None;
            self.reports.remove(&Operation::Images);
            self.reports.remove(&Operation::Clean);
        }
        if op == Operation::List {
            // 即使重扫失败也不能继续使用上一次的选择或验证结论。
            self.candidates.clear();
            self.select(0, None);
        }
        self.reports.remove(&op);
        self.running = Some(op);
    }

    fn finish(&mut self, op: Operation, outcome: Result<Output>) {
        self.running = None;
        let message = match outcome {
            Ok(Output::Images(images)) => {
                let summary = images.summary();
                self.images = Some(images);
                Ok(summary)
            }
            Ok(Output::Candidates(items)) => {
                self.candidates = items;
                Ok(match self.candidates.len() {
                    0 => "未找到规范命名的独立备份文件。请先在“账号与数据”中备份。".to_owned(),
                    count => {
                        format!("共 {count} 个候选，按修改时间从新到旧排列。列出不代表已通过验证。")
                    }
                })
            }
            Ok(Output::Report(report)) => {
                Ok(format!("{} · 快照\n{report}", crate::model::local_time()))
            }
            // 不展示错误链中的文件路径、原始 SQL 或记录内容。
            Err(_) => Err(match op {
                Operation::Database => {
                    "预演失败，请检查账本状态、未完成恢复和临时磁盘空间后重试。".into()
                }
                Operation::Verify => "验证未通过，请核对备份格式、完整性与可用空间，重新扫描后再试。".into(),
                Operation::Clean => "清理未完成，请重新扫描。".into(),
                Operation::Plan => "登记失败。请选择本机固定盘上可写的私有父目录，不可位于原数据目录内、指向链接或已有同名子目录。请重新盘点核对。".into(),
                _ => "扫描失败，请确认目录可读、不是链接且条目数量未超限。".into(),
            }),
        };
        self.reports.insert(op, message);
    }

    fn feedback(&self, op: Operation, p: Palette) -> Option<Div> {
        let (message, color) = match self.reports.get(&op)? {
            Ok(report) => (report, p.ink),
            Err(reason) => (reason, p.danger),
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w_0()
                .text_color(color)
                .children(message.lines().map(|line| text(line.to_owned()))),
        )
    }
}

impl LotteryApp {
    fn maintenance_blocked(&self, cx: &App) -> bool {
        self.preview
            || self.exiting
            || self.ui_suspended
            || self.page != Page::Tools
            || self.tools_tab != TAB
            || self.maintenance.running.is_some()
            || self.data_directory_gate(cx).backup_controls_blocked()
    }

    fn run_maintenance(&mut self, op: Operation, cx: &mut Context<Self>) {
        self.dispatch_maintenance(op, None, cx);
    }

    fn dispatch_maintenance(
        &mut self,
        op: Operation,
        change: Option<(Option<PathBuf>, bool)>,
        cx: &mut Context<Self>,
    ) {
        let Some(lease) = self.begin_data_read(cx, self.maintenance_blocked(cx)) else {
            return;
        };
        let selected = if op == Operation::Verify {
            let Some(item) = self.maintenance.selection() else {
                return;
            };
            Some(item.clone())
        } else {
            None
        };
        let images = if op == Operation::Clean {
            if !self.maintenance.confirm_cleanup || self.maintenance.images.is_none() {
                return;
            }
            self.maintenance.images.take()
        } else {
            None
        };
        let history = self.config.history_retention_days;
        let logs = self.config.db_log_retention_days;
        self.maintenance.start(op);
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { (op.run(history, logs, selected, images, change), lease) });
        cx.spawn(async move |weak, cx| {
            let (result, _lease) = task.await;
            let _ = weak.update(cx, |ui, cx| {
                if ui.preview || ui.exiting || ui.data_directory_gate(cx).restore_pending_or_busy()
                {
                    ui.maintenance = Default::default();
                } else {
                    ui.maintenance.finish(op, result);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn directory_actions(&self, disabled: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .children(self.maintenance.feedback(Operation::Plan, p));
        if self.maintenance.running == Some(Operation::Plan) {
            return body.child(text("正在登记下次启动操作…"));
        }
        let migrated = store::dir() != store::default_dir();
        body = body.child(text(if migrated {
            "回退不会合并两份账本，原目录缺少迁移后的记录，请先备份核对。"
        } else {
            "选择本机私有父目录，下次启动确认后新建 BiliLotteryRust-Data 子目录，复制主库、配置与偏好。凭据、日志、备份、导出及图片留在原处，迁移后请重新登录。"
        }).text_sm().text_color(p.muted));
        body.child(
            row()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("directory-plan")
                        .small()
                        .disabled(disabled)
                        .label(if migrated {
                            "登记回退至原目录"
                        } else {
                            "选择迁移父目录…"
                        })
                        .on_click(cx.listener(move |ui, _, window, cx| {
                            if ui.maintenance_blocked(cx) {
                                return;
                            }
                            if migrated {
                                ui.dispatch_maintenance(Operation::Plan, Some((None, false)), cx);
                                return;
                            }
                            let paths = cx.prompt_for_paths(PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: Some("选择本机私有父目录（下次启动再次确认）".into()),
                            });
                            cx.spawn_in(window, async move |weak, cx| {
                                let selected = paths.await;
                                let _ = cx.update(|_, cx| {
                                    weak.update(cx, |ui, cx| match selected {
                                        Ok(Ok(Some(paths))) => {
                                            if let Some(parent) = paths.into_iter().next() {
                                                ui.dispatch_maintenance(
                                                    Operation::Plan,
                                                    Some((Some(parent), false)),
                                                    cx,
                                                );
                                            }
                                        }
                                        Ok(Ok(None)) => (),
                                        _ => {
                                            ui.report(Err(anyhow::anyhow!("无法选择目录")), "", cx)
                                        }
                                    })
                                });
                            })
                            .detach();
                        })),
                )
                .child(
                    Button::new("directory-cancel")
                        .small()
                        .disabled(disabled)
                        .label("取消待执行切换")
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.dispatch_maintenance(Operation::Plan, Some((None, true)), cx)
                        })),
                ),
        )
    }

    fn cache_actions(&self, disabled: bool, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let state = &self.maintenance;
        if state.running == Some(Operation::Clean) {
            return Some(div().child(text("正在逐个复核并清理旧图片…")));
        }
        let count = state.images.as_ref().map_or(0, |preview| preview.count());
        if count == 0 {
            return state.feedback(Operation::Clean, p);
        }
        let body = row().flex_wrap().gap_2().justify_end();
        if !state.confirm_cleanup {
            return Some(body.child(
                Button::new("maintenance-clean-review")
                    .small()
                    .label(format!("清理旧图片（本批 {count} 个）"))
                    .disabled(disabled)
                    .on_click(cx.listener(|ui, _, _, cx| {
                        if !ui.maintenance_blocked(cx) {
                            ui.maintenance.confirm_cleanup = true;
                            cx.notify();
                        }
                    })),
            ));
        }
        let body = body.child(text(format!(
            "仅永久删除本次扫描中满 30 天未修改的 {count} 个缓存文件。占用、链接或改动过的文件会跳过。图片可能需要重新下载。"
        )).text_color(p.amber));
        Some(body.child(
            row()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("maintenance-clean-confirm")
                        .small()
                        .label("确认清理")
                        .disabled(disabled)
                        .on_click(
                            cx.listener(|ui, _, _, cx| ui.run_maintenance(Operation::Clean, cx)),
                        ),
                )
                .child(
                    Button::new("maintenance-clean-cancel")
                        .small()
                        .label("取消")
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.maintenance.confirm_cleanup = false;
                            cx.notify();
                        })),
                ),
        ))
    }

    fn maintenance_backups(&self, disabled: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.maintenance;
        let page = state.page;
        let pages = state.candidates.len().div_ceil(PAGE_SIZE);
        let mut body = div().flex().flex_col().gap_2();
        for (index, item) in state
            .candidates
            .iter()
            .enumerate()
            .skip(page * PAGE_SIZE)
            .take(PAGE_SIZE)
        {
            let chosen = state.selected == Some(index);
            let id = item.id.clone();
            body = body.child(
                row()
                    .gap_2()
                    .child(
                        Button::new(("maintenance-item", index))
                            .small()
                            .toggled(chosen)
                            .label(if chosen { "已选" } else { "选择" })
                            .accessibility_label(format!(
                                "{}备份 {}",
                                if chosen { "已选择" } else { "选择" },
                                item.id
                            ))
                            .disabled(disabled)
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                if !ui.maintenance_blocked(cx)
                                    && ui.maintenance.page == page
                                    && ui
                                        .maintenance
                                        .candidates
                                        .get(index)
                                        .is_some_and(|item| item.id == id)
                                {
                                    ui.maintenance.select(page, Some(index));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(text(item.id.clone()).min_w_0().flex_1().truncate())
                    .child(
                        text(format!("{:.1} KiB", item.bytes as f64 / 1024.))
                            .text_xs()
                            .text_color(p.muted),
                    ),
            );
        }
        if pages > 1 {
            let mut pager = row()
                .flex_wrap()
                .child(text(format!("第 {} / {pages} 页", page + 1)));
            for (id, label, target) in [
                ("maintenance-prev", "上一页", page.checked_sub(1)),
                (
                    "maintenance-next",
                    "下一页",
                    (page + 1 < pages).then_some(page + 1),
                ),
            ] {
                pager = pager.child(
                    Button::new(id)
                        .small()
                        .label(label)
                        .disabled(disabled || target.is_none())
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            if let Some(target) = target.filter(|_| !ui.maintenance_blocked(cx)) {
                                ui.maintenance.select(target, None);
                                cx.notify();
                            }
                        })),
                );
            }
            body = body.child(pager);
        }
        let selection = state.selection().map(|item| item.id.clone());
        body.child(
            row()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("maintenance-verify")
                        .primary()
                        .small()
                        .label(if state.running == Some(Operation::Verify) {
                            "正在隔离验证…"
                        } else {
                            "验证所选备份"
                        })
                        .disabled(disabled || selection.is_none())
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            if selection.is_some()
                                && ui.maintenance.selection().map(|item| &item.id)
                                    == selection.as_ref()
                            {
                                ui.run_maintenance(Operation::Verify, cx);
                            }
                        })),
                )
                .child(
                    text(state.selection().map_or_else(
                        || "请先选择一个候选文件".to_owned(),
                        |item| format!("所选：{}", item.id),
                    ))
                    .text_xs()
                    .text_color(p.muted),
                ),
        )
        .children(state.feedback(Operation::Verify, p))
    }

    pub(super) fn maintenance_view(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let disabled = self.maintenance_blocked(cx);
        let notice = if self.preview {
            "示例预览不读取本机目录、数据库或备份。"
        } else if self.data_directory_gate(cx).backup_controls_blocked() {
            "请等待账本加载、备份、同步或恢复完成后再操作。"
        } else {
            "仅在点击后读取本机数据。结果为当次快照，数据变更后请重新检查。"
        };
        let mut page = form_panel(p).child(
            section_heading(IconName::Database, "系统维护", p)
                .py_1()
                .child(text(notice).flex_1().min_w_0().text_sm().text_color(p.muted)),
        );
        for (op, id, title, description, label) in [
            (
                Operation::Images,
                "maintenance-images",
                "图片缓存管理",
                "统计头像与奖品图片。扫描不会删除，清理需再次确认，每批最多 500 个。",
                "扫描缓存",
            ),
            (
                Operation::Database,
                "maintenance-database",
                "数据库维护向导",
                "在临时副本上检查完整性，按已保存的保留期模拟清理并核对结果。主库不变。",
                "预演维护",
            ),
            (
                Operation::List,
                "maintenance-list",
                "隔离备份验证",
                "先扫描本机备份目录，再选中一个 .db 或 .blb 文件进行隔离验证。不执行恢复。",
                "扫描备份",
            ),
            (
                Operation::Directory,
                "maintenance-directory",
                "数据目录管理",
                "盘点当前目录，登记迁移或回退。切换仅在安全退出后、下次启动时再次确认。",
                "盘点目录",
            ),
        ] {
            let line = row()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(tool_title(title))
                        .child(
                            text(description)
                                .text_sm()
                                .text_color(p.muted)
                                .max_w(rems(48.)),
                        ),
                )
                .child(
                    Button::new(id)
                        .small()
                        .label(if self.maintenance.running == Some(op) {
                            "处理中…"
                        } else {
                            label
                        })
                        .disabled(disabled)
                        .on_click(cx.listener(move |ui, _, _, cx| ui.run_maintenance(op, cx))),
                );
            let section = form_row(("maintenance-row", op as usize), p)
                .flex_col()
                .items_stretch()
                .gap_2()
                .border_t_1()
                .border_color(p.line)
                .text_sm()
                .child(line)
                .children(self.maintenance.feedback(op, p))
                .when(op == Operation::Directory && !self.preview, |d| {
                    d.child(self.directory_actions(disabled, p, cx))
                })
                .when(op == Operation::Images, |d| {
                    d.children(self.cache_actions(disabled, p, cx))
                })
                .when(
                    op == Operation::List && !self.maintenance.candidates.is_empty(),
                    |d| d.child(self.maintenance_backups(disabled, p, cx)),
                );
            page = page.child(section);
        }
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn listing_never_selects_and_rescanning_invalidates_verification_even_on_failure() -> Result<()>
    {
        let dir = crate::webdav::tests::Sandbox::new();
        let folder = dir.0.join("backups");
        std::fs::create_dir(&folder)?;
        for n in 1..=PAGE_SIZE + 1 {
            std::fs::write(
                folder.join(format!("daily-2026-01-{n:02}.db")),
                b"candidate",
            )?;
        }
        let mut state = Maintenance::default();
        state.start(Operation::List);
        state.finish(
            Operation::List,
            Ok(Output::Candidates(backend::backups(&dir.0)?)),
        );
        assert!(state.selection().is_none());
        state.select(0, Some(0));
        assert!(state.selection().is_some());
        state.start(Operation::Verify);
        state.select(1, Some(PAGE_SIZE));
        assert_eq!(state.selected, Some(0));
        state.finish(Operation::Verify, Ok(Output::Report("old".into())));
        state.select(1, None);
        assert!(state.selection().is_none() && !state.reports.contains_key(&Operation::Verify));
        state.select(1, Some(0));
        assert!(state.selection().is_none());
        state.select(1, Some(PAGE_SIZE));
        assert!(state.selection().is_some());
        state.start(Operation::List);
        state.finish(Operation::List, Err(anyhow::anyhow!("private-marker")));
        assert!(state.selection().is_none() && state.candidates.is_empty());
        assert!(!state.reports[&Operation::List]
            .as_ref()
            .unwrap_err()
            .contains("private-marker"));
        Ok(())
    }
}
