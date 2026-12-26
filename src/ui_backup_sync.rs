//! 可选备份与多设备同步入口，后台准备与本机独占应用分为两个显式阶段。
use super::*;
use crate::{
    backup_bundle::{self as bundle, Options},
    database::sync::{self, Conflict},
    webdav_sync,
};

#[derive(Clone)]
pub(in crate::ui) enum Plan {
    Bundle(bundle::Loaded),
    Sync(webdav_sync::Prepared),
    Resolve(Conflict, bool),
}
pub(in crate::ui) struct BackupSync {
    pub saved: Option<Options>,
    pub draft: Options,
    pub load_error: Option<String>,
    pub local: Entity<InputState>,
    pub remote: Entity<InputState>,
    pub last_path: String,
    pub busy: bool,
    pub waiting: bool,
    pub applying: bool,
    pub poisoned: bool,
    pub reloading: bool,
    pub prepared: Option<Plan>,
    pub message: String,
    pub failed: bool,
    pub conflicts: Vec<Conflict>,
    pub conflict_count: usize,
    pub conflict_page: usize,
    paging_conflicts: bool,
}
impl BackupSync {
    pub fn new(preview: bool, window: &mut Window, cx: &mut Context<LotteryApp>) -> Self {
        let loaded = if preview {
            Ok(Options::default())
        } else {
            Options::load(&store::dir())
        };
        let (saved, draft, load_error) = match loaded {
            Ok(options) => (Some(options.clone()), options, None),
            Err(error) => (
                None,
                Options::default(),
                Some(format!("备份内容设置无法读取；原文件已保留：{error:#}")),
            ),
        };
        Self {
            saved,
            draft,
            load_error,
            local: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(".blb 路径，留空使用刚生成的包")
            }),
            remote: cx
                .new(|cx| InputState::new(window, cx).placeholder("bili-backup-<SHA256>.json")),
            last_path: String::new(),
            busy: false,
            waiting: false,
            applying: false,
            poisoned: false,
            reloading: false,
            prepared: None,
            message: "同步只合并抽奖记录与中奖跟进，冲突由你选择。".into(),
            failed: false,
            conflicts: Vec::new(),
            conflict_count: 0,
            conflict_page: 0,
            paging_conflicts: false,
        }
    }
    pub fn options(&self) -> Result<Options> {
        self.saved
            .clone()
            .context("备份内容配置读取失败，请先修复原文件并重启")
    }
}
impl LotteryApp {
    fn sync_disabled(&self, cx: &App) -> bool {
        self.backup_sync.paging_conflicts || self.sync_controls_disabled(cx)
    }

    // 翻页仍占用备份互斥锁，但不把整个同步面板切换成「备份中」。
    fn sync_controls_disabled(&self, cx: &App) -> bool {
        let gate = self.data_directory_gate(cx);
        self.preview
            || self.exiting
            || gate.restore_pending_or_busy()
            || (gate.backup && !self.backup_sync.paging_conflicts)
            || self.backup_sync.waiting
            || self.backup_sync.poisoned
    }
    pub(super) fn backup_sync_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let disabled = self.sync_controls_disabled(cx);
        let needs_webdav = !self.webdav.network_ready() || self.webdav.dirty(cx);
        let remote_disabled = disabled || needs_webdav;
        let dirty = self.backup_sync.saved.as_ref() != Some(&self.backup_sync.draft);
        let options = [
            (
                "records",
                "业务记录及中奖跟进",
                self.backup_sync.draft.records,
            ),
            (
                "medals",
                "勋章缓存和任务摘要",
                self.backup_sync.draft.medals,
            ),
            (
                "configuration",
                "普通配置（恢复时关闭自动执行）",
                self.backup_sync.draft.configuration,
            ),
            (
                "preferences",
                "界面偏好",
                self.backup_sync.draft.preferences,
            ),
        ];
        let section = |title: &'static str| {
            div()
                .pt_3()
                .border_t_1()
                .border_color(p.line)
                .child(text(title).text_sm().font_weight(FontWeight::SEMIBOLD))
        };
        let mut controls = col().gap_2()
            .child(section("备份内容"))
            .child(text("完整 .db 安全副本继续保留；.blb 包只包含选中内容。凭据、WebView 登录资料、运行日志和头像不进入包。缺失组件不会清空本机数据。")
                .text_xs().text_color(p.muted));
        if self.backup_sync.poisoned {
            controls = controls.child(action_row().child(
                Button::new("sync-safe-exit")
                    .label("安全退出，重启前请核对恢复状态")
                    .disabled(self.json_saving)
                    .on_click(cx.listener(|ui, _, _, cx| {
                        // 所有维护写入已结束且仍锁住业务，不再刷新普通配置或偏好覆盖恢复记录。
                        if !ui.backup_sync.busy
                            && !ui.json_saving
                            && !ui.backup_sync.applying
                            && !ui.restore_reloading
                            && !ui.backup_sync.reloading
                            && ui.runner.is_none()
                            && !ui.medal_panel.read(cx).busy()
                        {
                            cx.quit();
                        }
                    })),
            ));
        }
        let mut choices = action_row();
        for (name, label, checked) in options {
            let option = row()
                .flex_1()
                .min_w(rems(24.))
                .rounded_lg()
                .bg(p.soft)
                .px_3()
                .py_2()
                .justify_between()
                .flex_wrap()
                .child(text(label).text_sm())
                .child(
                    Switch::new(format!("bundle-option-{name}"))
                        .checked(checked)
                        .accessibility_label(label)
                        .disabled(disabled || self.backup_sync.load_error.is_some())
                        .on_click(cx.listener(move |ui, value, _, cx| {
                            if ui.sync_disabled(cx) || ui.backup_sync.load_error.is_some() {
                                return;
                            }
                            match name {
                                "records" => ui.backup_sync.draft.records = *value,
                                "medals" => ui.backup_sync.draft.medals = *value,
                                "configuration" => ui.backup_sync.draft.configuration = *value,
                                _ => ui.backup_sync.draft.preferences = *value,
                            }
                            cx.notify();
                        })),
                );
            #[cfg(test)]
            let option =
                option.on_children_prepainted(move |bounds, _, _| tests::record(name, bounds[1]));
            choices = choices.child(option);
        }
        let actions = action_row()
            .child(
                Button::new("bundle-options-save")
                    .when(dirty, |button| button.primary())
                    .label("保存备份内容")
                    .disabled(disabled || !dirty || self.backup_sync.load_error.is_some())
                    .on_click(cx.listener(|ui, _, _, cx| ui.save_backup_options(cx))),
            )
            .child(
                Button::new("bundle-create")
                    .label("生成可选备份包")
                    .disabled(disabled || self.backup_sync.saved.is_none())
                    .on_click(cx.listener(|ui, _, _, cx| ui.create_backup_bundle(false, cx))),
            )
            .child(
                Button::new("bundle-upload")
                    .label("备份到 WebDAV")
                    .tooltip("按已保存的备份选项生成备份包，并上传到 WebDAV。")
                    .disabled(remote_disabled || self.backup_sync.saved.is_none())
                    .on_click(cx.listener(|ui, _, _, cx| ui.create_backup_bundle(true, cx))),
            );
        #[cfg(test)]
        let actions = actions.on_children_prepainted(|b, _, _| {
            tests::record("save", b[0]);
            tests::record("create", b[1]);
            tests::record("upload", b[2]);
        });
        let preview_row = |label: &'static str,
                           input: &Entity<InputState>,
                           aria: &'static str,
                           button: Button| {
            action_row()
                .child(text(label).text_sm().w(rems(4.5)).flex_shrink_0())
                .child(div().flex_1().min_w(rems(16.)).child(
                    Input::new(input).aria_label(aria).disabled(disabled),
                ))
                .child(button)
        };
        let local = preview_row(
            "本地文件",
            &self.backup_sync.local,
            "可选备份包路径",
            Button::new("bundle-preview")
                .label("预览备份包")
                .accessibility_label("预览本地备份包")
                .disabled(disabled)
                .on_click(cx.listener(|ui, _, _, cx| ui.preview_backup_bundle(false, cx))),
        );
        let remote = preview_row(
            "WebDAV",
            &self.backup_sync.remote,
            "WebDAV 备份清单文件名",
            Button::new("bundle-download")
                .label("下载并预览")
                .accessibility_label("下载并预览 WebDAV 备份")
                .disabled(remote_disabled)
                .on_click(cx.listener(|ui, _, _, cx| ui.preview_backup_bundle(true, cx))),
        );
        let sync = action_row()
            .child(
                Button::new("sync-prepare")
                    .label("准备 WebDAV 同步")
                    .disabled(remote_disabled)
                    .on_click(cx.listener(|ui, _, _, cx| ui.prepare_device_sync(cx))),
            )
            .child(
                Button::new("sync-conflicts-refresh")
                    .icon(IconName::RefreshCw)
                    .label(format!("查看同步冲突（{}）", self.backup_sync.conflict_count))
                    .tooltip("刷新并查看本机待处理的同步冲突")
                    .disabled(disabled)
                    .on_click(cx.listener(|ui, _, _, cx| ui.refresh_sync_conflicts(0, cx))),
            );
        #[cfg(test)]
        let local = local.on_children_prepainted(|b, _, _| {
            tests::record("local", b[1]);
            tests::record("preview", b[2]);
        });
        #[cfg(test)]
        let remote = remote.on_children_prepainted(|b, _, _| {
            tests::record("remote", b[1]);
            tests::record("download", b[2]);
        });
        #[cfg(test)]
        let sync = sync.on_children_prepainted(|b, _, _| {
            tests::record("prepare", b[0]);
            tests::record("conflicts", b[1]);
        });
        controls = controls.child(choices).child(actions)
            .child(text(if dirty {
                "备份内容有未保存修改；手动和自动任务仍使用已保存内容，退出会丢失草稿。"
            } else {
                "备份任务使用已保存选项；同一天修改选项并保存后，会重新生成选中组件。"
            }).text_xs().text_color(if dirty { p.amber } else { p.muted }))
            .when_some(self.backup_sync.load_error.clone(), |d, e| d.child(text(e).text_sm().text_color(p.danger)))
            .child(section("预览备份包"))
            .child(local)
            .child(remote)
            .when(needs_webdav && !self.preview, |d| {
                d.child(text("使用云端备份和同步前，请在「WebDAV」页填写并保存有效配置。")
                    .text_xs().text_color(p.muted))
            })
            .child(section("多设备同步"))
            .child(text("按账号、房间、类型和活动号合并，不按设备时间覆盖。准备同步会先核对并更新远端，确认后才暂停任务并应用到本机。不会导入取关授权或自动发起平台请求。")
                .text_xs().text_color(p.muted))
            .child(sync);
        if let Some(plan) = &self.backup_sync.prepared {
            let summary=match plan {
                Plan::Bundle(loaded)=>format!("已校验包：{}",loaded.manifest.components.iter().map(|c|format!("{} {}字节 SHA256 {}",component_label(&c.kind),c.size,&c.hash[..12])).collect::<Vec<_>>().join("；")),
                Plan::Sync(p)=>format!("同步计划：{}个记录版本，{}个跟进版本；上传{}字节，下载{}字节，新增{}个压缩对象，412重试{}次。",p.data.records.len(),p.data.claims.len(),p.traffic.uploaded,p.traffic.downloaded,p.traffic.objects,p.traffic.retries),
                Plan::Resolve(_,_)=>"已选择冲突版本，等待独占维护应用。".into(),
            };
            controls = controls
                .child(text(summary).text_xs().text_color(p.accent))
                .child({
                    let actions = action_row()
                        .child(
                            Button::new("bundle-apply")
                                .label("我已核对，暂停任务并合并到本机")
                                .disabled(disabled)
                                .on_click(
                                    cx.listener(|ui, _, _, cx| ui.begin_backup_sync_apply(cx)),
                                ),
                        )
                        .child(
                            Button::new("bundle-cancel")
                                .label("取消本机应用")
                                .disabled(disabled)
                                .on_click(cx.listener(|ui, _, _, cx| {
                                    if ui.sync_disabled(cx) {
                                        return;
                                    }
                                    ui.backup_sync.prepared = None;
                                    cx.notify();
                                })),
                        );
                    #[cfg(test)]
                    let actions = actions.on_children_prepainted(|b, _, _| {
                        tests::record("apply", b[0]);
                        tests::record("cancel", b[1]);
                    });
                    actions
                });
        }
        controls = controls.child(
            text(if self.backup_sync.busy && !self.backup_sync.paging_conflicts {
                "备份/同步任务进行中，请等待…".into()
            } else {
                self.backup_sync.message.clone()
            })
            .text_xs()
            .text_color(if self.backup_sync.failed { p.danger } else { p.muted }),
        );
        for conflict in &self.backup_sync.conflicts {
            let left = conflict.clone();
            let right = conflict.clone();
            let label = if conflict.domain == "claim" {
                "中奖跟进"
            } else {
                "抽奖记录"
            };
            controls = controls.child(
                col()
                    .id(format!("sync-conflict-{}", conflict.id))
                    .border_1()
                    .border_color(p.line)
                    .p_2()
                    .gap_1()
                    .child(
                        text(format!(
                            "{label}冲突 · 房间{} · {}活动{} · 账号末位{}",
                            conflict.key.room,
                            conflict.key.kind,
                            conflict.key.lot,
                            conflict.key.uid % 10000
                        ))
                        .text_sm(),
                    )
                    .child(
                        text(format!(
                            "版本甲：{}",
                            conflict_description(&conflict.domain, &conflict.left)
                        ))
                        .text_xs(),
                    )
                    .child(
                        text(format!(
                            "版本乙：{}",
                            conflict_description(&conflict.domain, &conflict.right)
                        ))
                        .text_xs(),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new(format!("sync-choose-left-{}", conflict.id))
                                    .label("选用甲，保留冲突历史")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |ui, _, _, cx| {
                                        if ui.sync_disabled(cx) {
                                            return;
                                        }
                                        ui.backup_sync.prepared =
                                            Some(Plan::Resolve(left.clone(), false));
                                        ui.begin_backup_sync_apply(cx);
                                    })),
                            )
                            .child(
                                Button::new(format!("sync-choose-right-{}", conflict.id))
                                    .label("选用乙，保留冲突历史")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |ui, _, _, cx| {
                                        if ui.sync_disabled(cx) {
                                            return;
                                        }
                                        ui.backup_sync.prepared =
                                            Some(Plan::Resolve(right.clone(), true));
                                        ui.begin_backup_sync_apply(cx);
                                    })),
                            ),
                    ),
            );
        }
        if self.backup_sync.conflict_count > 8 {
            controls = controls.child(
                row()
                    .gap_2()
                    .child(
                        Button::new("sync-conflicts-prev")
                            .label("上一页冲突")
                            .disabled(disabled || self.backup_sync.conflict_page == 0)
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.refresh_sync_conflicts(
                                    ui.backup_sync.conflict_page.saturating_sub(1),
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("sync-conflicts-next")
                            .label("下一页冲突")
                            .disabled(
                                disabled
                                    || (self.backup_sync.conflict_page + 1) * 8
                                        >= self.backup_sync.conflict_count,
                            )
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.refresh_sync_conflicts(ui.backup_sync.conflict_page + 1, cx)
                            })),
                    ),
            );
        }
        // 依据真正用于请求的已保存配置。
        if let Some(warning) = http_warning(self.webdav.saved.as_ref().map(|saved| &saved.config)) {
            let warning = col().child(text(warning).text_xs().text_color(p.amber));
            #[cfg(test)]
            let warning =
                warning.on_children_prepainted(|b, _, _| tests::record("http-warning", b[0]));
            controls = controls.child(warning);
        }
        controls
    }
    fn save_backup_options(&mut self, cx: &mut Context<Self>) {
        if self.sync_disabled(cx) || self.backup_sync.load_error.is_some() {
            return;
        }
        let options = self.backup_sync.draft.clone();
        match options.save(&store::dir()) {
            Ok(()) => {
                self.backup_sync.saved = Some(options);
                self.backup_sync.message = "备份内容已保存；未保存的草稿不会影响任务。".into();
                self.backup_sync.failed = false;
                self.daily_backup = DailyBackup::Pending;
            }
            Err(error) => {
                self.backup_sync.message = format!("备份内容未生效，原选项保留：{error:#}");
                self.backup_sync.failed = true;
            }
        }
        cx.notify();
    }
    pub(in crate::ui) fn create_backup_bundle(&mut self, upload: bool, cx: &mut Context<Self>) {
        if self.sync_disabled(cx) {
            return;
        }
        let options = match self.backup_sync.options() {
            Ok(o) => o,
            Err(e) => {
                self.report(Err(e), "", cx);
                return;
            }
        };
        let remote = if upload {
            if self.webdav.dirty(cx) || !self.webdav.network_ready() {
                return;
            }
            self.webdav.saved.as_ref().map(|s| s.config.clone())
        } else {
            None
        };
        if upload && remote.is_none() {
            return;
        }
        self.backup_sync.busy = true;
        let task = cx.background_executor().spawn(async move {
            let dir = store::dir();
            let _safety = crate::database::backup(&dir)?;
            let loaded = bundle::capture(&dir, &options)?;
            let path = bundle::write(&dir, &loaded)?;
            Ok::<_, anyhow::Error>((path, loaded))
        });
        cx.spawn(async move |weak, cx| {
            let (path, loaded) = match task.await {
                Ok(local) => local,
                Err(e) => {
                    let _ = weak.update(cx, |ui, cx| {
                        ui.backup_sync.busy = false;
                        ui.backup_sync.message =
                            format!("可选备份失败；已生成的本地副本保留：{e:#}");
                        ui.backup_sync.failed = true;
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = weak.update(cx, |ui, cx| {
                ui.backup_sync.last_path = path.to_string_lossy().into_owned();
                ui.backup_sync.message = format!("可选备份包已保存：{}", path.display());
                ui.backup_sync.failed = false;
                ui.backup_sync.busy = remote.is_some();
                cx.notify();
            });
            let Some(config) = remote else {
                return;
            };
            let upload = cx
                .background_executor()
                .spawn(async move { webdav_sync::upload_bundle(&config, &loaded) })
                .await;
            let _ = weak.update(cx, |ui, cx| {
                ui.backup_sync.busy = false;
                ui.backup_sync.failed = upload.is_err();
                ui.backup_sync.message = match upload {
                    Ok(t) => format!(
                        "可选备份包已保存：{}；WebDAV对象{}个，上传{}字节，下载{}字节",
                        path.display(),
                        t.objects,
                        t.uploaded,
                        t.downloaded
                    ),
                    Err(e) => format!(
                        "WebDAV 上传失败：{e:#}；本地备份包已保存：{}",
                        path.display()
                    ),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn preview_backup_bundle(&mut self, remote: bool, cx: &mut Context<Self>) {
        if self.sync_disabled(cx) {
            return;
        }
        let path = self.backup_sync.local.read(cx).value().to_string();
        let path = if path.trim().is_empty() {
            self.backup_sync.last_path.clone()
        } else {
            path
        };
        let name = self.backup_sync.remote.read(cx).value().to_string();
        let config = self.webdav.saved.as_ref().map(|s| s.config.clone());
        if remote && (config.is_none() || self.webdav.dirty(cx) || !self.webdav.network_ready()) {
            return;
        }
        self.backup_sync.busy = true;
        self.backup_sync.prepared = None;
        let task = cx.background_executor().spawn(async move {
            if remote {
                webdav_sync::download_bundle(&config.unwrap(), name.trim())
            } else {
                bundle::read(std::path::Path::new(path.trim()))
            }
        });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |ui, cx| {
                ui.backup_sync.busy = false;
                match result {
                    Ok(loaded) => {
                        ui.backup_sync.prepared = Some(Plan::Bundle(loaded));
                        ui.backup_sync.message =
                            "包已校验；请核对组件后确认应用，未包含的组件保持不变。".into();
                        ui.backup_sync.failed = false;
                    }
                    Err(e) => {
                        ui.backup_sync.message = format!("备份预览失败，本机未应用：{e:#}");
                        ui.backup_sync.failed = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn prepare_device_sync(&mut self, cx: &mut Context<Self>) {
        if self.sync_disabled(cx) || self.webdav.dirty(cx) || !self.webdav.network_ready() {
            return;
        }
        let Some(config) = self.webdav.saved.as_ref().map(|s| s.config.clone()) else {
            return;
        };
        self.backup_sync.busy = true;
        self.backup_sync.prepared = None;
        let task = cx
            .background_executor()
            .spawn(async move { webdav_sync::prepare(&config, &store::dir()) });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |ui, cx| {
                ui.backup_sync.busy = false;
                match result {
                    Ok(prepared) => {
                        ui.backup_sync.prepared = Some(Plan::Sync(prepared));
                        ui.backup_sync.message =
                            "远端清单已校验/条件发布；本机尚未应用，请确认暂停后合并。".into();
                        ui.backup_sync.failed = false;
                    }
                    Err(e) => {
                        ui.backup_sync.message = format!("同步准备失败，本机未应用：{e:#}");
                        ui.backup_sync.failed = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn begin_backup_sync_apply(&mut self, cx: &mut Context<Self>) {
        if self.sync_disabled(cx) || self.backup_sync.prepared.is_none() {
            return;
        }
        self.set_restore_busy(true, cx);
        self.restore = LedgerRestore::StayPaused;
        self.resume_at = None;
        self.backup_sync.waiting = true;
        if let Some(runner) = &self.runner {
            runner.stop();
            self.stopping = true;
        }
        self.medal_panel.update(cx, |p, cx| p.stop(cx));
        self.backup_sync.message = "正在暂停监控与勋章任务，等待全部读写完成…".into();
        cx.notify();
    }
    pub(in crate::ui) fn advance_backup_sync(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.backup_sync.waiting
            || self.backup_sync.applying
            || self.data_directory_gate(cx).blocks_restore()
        {
            return;
        }
        let Some(plan) = self.backup_sync.prepared.take() else {
            return;
        };
        self.backup_sync.waiting = false;
        self.backup_sync.applying = true;
        self.backup_sync.busy = true;
        drop(self.recovered.take());
        self.history_reader = Default::default();
        self.clear_history();
        self.last_records_revision = u64::MAX;
        self.last_record_page = None;
        self.record_snapshot = None;
        let task = cx.background_executor().spawn(async move {
            let dir = store::dir();
            let result = match plan {
                Plan::Bundle(loaded) => bundle::apply(&dir, &loaded),
                Plan::Sync(p) => sync::apply(&dir, &p.data),
                Plan::Resolve(c, right) => sync::resolve(&dir, &c, right),
            };
            let blocked = recovery_lock_reason(&result, bundle::ensure_no_pending(&dir));
            (result, blocked)
        });
        let weak = cx.weak_entity();
        window.spawn(cx,async move|cx|{let (result,blocked)=task.await;let _=cx.update(|window,cx|weak.update(cx,|ui,cx|{
            ui.backup_sync.busy=false;ui.backup_sync.applying=false;
            if let Some(reason)=blocked {
                ui.backup_sync.poisoned=true;
                ui.backup_sync.failed=true;
                ui.backup_sync.message=format!("已锁住后续业务写入，请保留数据目录并安全退出。{reason}");
                cx.notify();return;
            }
            match result{Ok(summary)=>{ui.backup_sync.message=format!("本机合并已提交：新增{}条，更新{}条，待处理冲突{}项。{}正在重载，监控保持暂停。",summary.inserted,summary.changed,summary.conflicts,summary.rollback.map(|p|format!("完整回滚副本：{}。",p.display())).unwrap_or_else(||"完整回滚副本已保留在backups目录。".into()));ui.backup_sync.conflict_count=summary.conflicts;ui.backup_sync.failed=false;},Err(e)=>{ui.backup_sync.message=format!("应用失败，正在重载当前本机数据，监控保持暂停：{e:#}");ui.backup_sync.failed=true;}}
            let reload=(||->Result<()>{
                let config=store::load()?;
                ui.shared.lock().unwrap().configure_logs(Arc::new(config.clone()));
                ui.account_client.set_gaps(&config);ui.config=config;
                ui.ui_preferences=Preferences::load(&store::dir())?;ui.sync_form(window,cx);ui.sync_json(window,cx);
                Theme::change(theme_mode(&ui.config,window.appearance()),Some(window),cx);apply_theme(&ui.config,cx);window.set_rem_size(px(crate::ui_layout::rem_size(ui.config.ui_font_size)));
                let opener=crate::room_open::RoomOpener::from_config(&ui.config);
                ui.medal_panel.update(cx,|p,cx|p.reset_with_preferences(&ui.ui_preferences,opener,window,cx))?;Ok(())
            })();
            if let Err(e)=reload{ui.backup_sync.message.push_str(&format!(" 界面重载失败：{e:#}。监控保持暂停；请重启后核对，不要再次应用。"));ui.backup_sync.failed=true;ui.backup_sync.poisoned=true;cx.notify();return;}
            ui.backup_sync.reloading=true;ui.restore_reloading=true;ui.restore_ledger(cx);cx.notify();
        }));}).detach();
        cx.notify();
    }
    fn refresh_sync_conflicts(&mut self, page: usize, cx: &mut Context<Self>) {
        if self.sync_disabled(cx) {
            return;
        }
        self.backup_sync.paging_conflicts =
            page != self.backup_sync.conflict_page && !self.backup_sync.conflicts.is_empty();
        self.backup_sync.busy = true;
        let task = cx
            .background_executor()
            .spawn(async move { sync::conflicts(&store::dir(), page) });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |ui, cx| {
                ui.backup_sync.busy = false;
                ui.backup_sync.paging_conflicts = false;
                match result {
                    Ok((rows, total)) => {
                        ui.backup_sync.conflicts = rows;
                        ui.backup_sync.conflict_count = total;
                        // 与数据库的末页夹紧规则一致，冲突数缩减后仍能正常返回。
                        ui.backup_sync.conflict_page = page.min(total.saturating_sub(1) / 8);
                    }
                    Err(e) => {
                        ui.backup_sync.message = format!("读取冲突失败：{e:#}");
                        ui.backup_sync.failed = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        if !self.backup_sync.paging_conflicts {
            cx.notify();
        }
    }
}
fn recovery_lock_reason(result: &Result<sync::Summary>, check: Result<()>) -> Option<String> {
    match (result, check) {
        (Err(error), Err(check)) => Some(format!("{error:#}；{check:#}")),
        (Ok(_), Err(check)) => Some(format!("{check:#}")),
        (Err(error), Ok(())) if error.is::<bundle::UnconfirmedRecovery>() => {
            Some(format!("{error:#}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod recovery_lock_tests {
    use super::{recovery_lock_reason, sync};
    #[test]
    fn recovery_lock_keeps_both_application_and_journal_errors() {
        let result = Err(anyhow::anyhow!("写入失败"));
        let reason = recovery_lock_reason(&result, Err(anyhow::anyhow!("日志不可读"))).unwrap();
        assert!(reason.contains("写入失败") && reason.contains("日志不可读"));
        assert!(recovery_lock_reason(&result, Ok(())).is_none());
        assert!(recovery_lock_reason(
            &Ok(sync::Summary::default()),
            Err(anyhow::anyhow!("检查失败"))
        )
        .is_some());
    }
}

fn http_warning(config: Option<&crate::webdav::Config>) -> Option<&'static str> {
    let config = config?;
    if config.parse_endpoint().ok()?.scheme() != "http" {
        return None;
    }
    Some(if config.endpoint().is_ok() {
        "已保存 HTTP 地址是字面回环 IP；只连接本机且会绕过代理，但回环 HTTP 仍未加密，凭据和数据以明文传输。敏感数据建议使用可信本机服务。"
    } else if config.username.is_empty() {
        "已保存的旧 WebDAV HTTP 配置仍保留且可编辑，但备份与同步网络功能已停用。请改用 HTTPS 并保存。"
    } else {
        "已保存的旧 WebDAV HTTP 配置仍保留且可编辑，但用户名、密码、备份与同步网络功能已停用。请改用 HTTPS 并保存。"
    })
}
fn component_label(kind: &str) -> &str {
    match kind {
        "records" => "记录/跟进",
        "medals" => "勋章缓存/摘要",
        "configuration" => "普通配置",
        "preferences" => "界面偏好",
        _ => "未知",
    }
}
fn conflict_description(domain: &str, payload: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) else {
        return "内容无法显示，请先保留备份".into();
    };
    if domain == "claim" {
        format!(
            "阶段{}；备注{}",
            v["stage"],
            v["note"].as_str().unwrap_or("")
        )
    } else {
        format!(
            "{}；状态{}；{}",
            v["title"].as_str().unwrap_or(""),
            v["status"].as_str().unwrap_or(""),
            v["detail"].as_str().unwrap_or("")
        )
    }
}

#[cfg(test)]
#[path = "ui_backup_sync_tests.rs"]
mod tests;
