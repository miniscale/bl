//! WebDAV 草稿与生效配置分离；后台请求只使用最后一次成功保存的配置。
use super::*;
use crate::webdav::{Config, Stored};

pub(in crate::ui) struct WebDav {
    pub directory: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
    pub automatic_draft: bool,
    pub saved: Option<Stored>,
    pub load_error: Option<String>,
    pub busy: bool,
    pub message: String,
    pub failed: bool,
    retry: Option<(jiff::civil::Date, Instant)>,
}

impl WebDav {
    pub(in crate::ui) fn new(
        preview: bool,
        window: &mut Window,
        cx: &mut Context<LotteryApp>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let (saved, load_error) = if preview {
            (None, None)
        } else {
            match crate::webdav::load(&store::dir()) {
                Ok(saved) => (saved, None),
                Err(error) => (None, Some(format!("WebDAV 配置加载失败：{error:#}。原文件未改动；请备份并修复或移走数据目录中的 webdav.dpapi 后重启。"))),
            }
        };
        let config = saved.as_ref().map(|s| s.config.clone()).unwrap_or_default();
        let directory = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://服务器/已有目录/")
                .default_value(config.directory)
        });
        let username = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("用户名（匿名目录可留空）")
                .default_value(config.username)
        });
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("密码或应用专用密码")
                .masked(true)
                .default_value(config.password)
        });
        for input in [&directory, &username, &password] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |_, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                },
            ));
        }
        Self {
            directory,
            username,
            password,
            automatic_draft: config.automatic,
            saved,
            load_error,
            busy: false,
            message: "尚未测试连接".into(),
            failed: false,
            retry: None,
        }
    }

    fn draft(&self, cx: &App) -> Config {
        Config {
            directory: self.directory.read(cx).value().trim().to_owned(),
            username: self.username.read(cx).value().to_string(),
            password: self.password.read(cx).value().to_string(),
            automatic: self.automatic_draft,
        }
    }

    pub(in crate::ui) fn dirty(&self, cx: &App) -> bool {
        self.draft(cx)
            != self
                .saved
                .as_ref()
                .map(|s| s.config.clone())
                .unwrap_or_default()
    }

    pub(in crate::ui) fn automatic(&self) -> bool {
        saved_automatic(self.saved.as_ref())
    }

    pub(in crate::ui) fn network_ready(&self) -> bool {
        saved_network_ready(self.saved.as_ref())
    }

    fn daily_due(&self, today: jiff::civil::Date, now: Instant) -> bool {
        daily_due(
            self.automatic(),
            self.busy,
            self.saved.as_ref().and_then(|s| s.last_success.as_deref()),
            self.retry,
            today,
            now,
        )
    }
}

fn saved_network_ready(saved: Option<&Stored>) -> bool {
    saved.is_some_and(|s| s.config.endpoint().is_ok())
}

fn saved_automatic(saved: Option<&Stored>) -> bool {
    saved.is_some_and(|s| s.config.automatic && s.config.endpoint().is_ok())
}

fn daily_due(
    automatic: bool,
    busy: bool,
    last_success: Option<&str>,
    retry: Option<(jiff::civil::Date, Instant)>,
    today: jiff::civil::Date,
    now: Instant,
) -> bool {
    automatic
        && !busy
        && last_success != Some(today.to_string().as_str())
        && !retry.is_some_and(|(day, at)| day == today && now < at)
}

fn daily_config_changed_retry(
    daily: Option<jiff::civil::Date>,
    now: Instant,
) -> Option<(jiff::civil::Date, Instant)> {
    daily.map(|day| (day, now + Duration::from_secs(300)))
}

fn local_day_ready(local: &DailyBackup, today: jiff::civil::Date) -> bool {
    matches!(local, DailyBackup::Done { day, .. } if *day == today)
}

// 对生效状态的唯一写入在磁盘成功提交之后；失败不会替换旧配置或每日成功记录。
fn commit(
    saved: &mut Option<Stored>,
    config: Config,
    write: impl FnOnce(&Stored) -> Result<()>,
) -> Result<()> {
    let next = Stored {
        config,
        last_success: None,
        options_hash: None,
    };
    write(&next)?;
    *saved = Some(next);
    Ok(())
}

// 每日任务只可把成功元数据合并到仍与启动快照相同的配置；保留最新配置及其其余字段。
fn merge_daily_success(
    current: Option<&Stored>,
    started: &Stored,
    day: &str,
    options_hash: &str,
) -> Option<Stored> {
    let current = current?;
    if current.config != started.config {
        return None;
    }
    let mut next = current.clone();
    next.last_success = Some(day.to_owned());
    next.options_hash = Some(options_hash.to_owned());
    Some(next)
}

// 失败时保留内存中的已保存配置；磁盘写入成功后才发布新元数据。
fn commit_daily_success(
    saved: &mut Option<Stored>,
    started: &Stored,
    day: &str,
    options_hash: &str,
    write: impl FnOnce(&Stored) -> Result<()>,
) -> Result<bool> {
    let Some(next) = merge_daily_success(saved.as_ref(), started, day, options_hash) else {
        return Ok(false);
    };
    write(&next)?;
    *saved = Some(next);
    Ok(true)
}

impl LotteryApp {
    pub(super) fn webdav_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let blocked =
            self.preview || self.exiting || self.data_directory_gate(cx).backup_controls_blocked();
        let dirty = self.webdav.dirty(cx);
        let editable = !blocked && self.webdav.load_error.is_none();
        let saved = self.webdav.network_ready();
        let http_notice = self.webdav.saved.as_ref().and_then(|s| {
            let parsed = s.config.parse_endpoint().ok()?;
            (parsed.scheme() == "http").then(|| {
                if s.config.endpoint().is_ok() {
                    "已保存 HTTP 地址是字面回环 IP；只连接本机且会绕过代理，但回环 HTTP 仍未加密，凭据和数据以明文传输。敏感数据建议使用可信本机服务。"
                } else {
                    "已保存的旧 HTTP 配置仍保留且可编辑，但网络功能已停用。请改用 HTTPS 并保存后继续。"
                }
            })
        });
        let status = if self.webdav.busy {
            "WebDAV 任务进行中，请等待完成…"
        } else {
            &self.webdav.message
        };
        let actions = row()
            .gap_2()
            .flex_wrap()
            .child(
                Button::new("webdav-save")
                    .label("加密保存 WebDAV 配置")
                    .disabled(!editable || !dirty)
                    .on_click(cx.listener(|ui, _, _, cx| ui.save_webdav(cx))),
            )
            .child(
                Button::new("webdav-test")
                    .label("测试连接")
                    .disabled(blocked || !saved || dirty)
                    .on_click(cx.listener(|ui, _, _, cx| ui.test_webdav(cx))),
            )
            .child(
                Button::new("webdav-backup")
                    .label("立即备份到 WebDAV")
                    .disabled(blocked || !saved || dirty)
                    .on_click(cx.listener(|ui, _, _, cx| ui.backup_webdav(None, cx))),
            );
        #[cfg(test)]
        let actions = actions
            .on_children_prepainted(|items, _, _| super::render_tests::WEBDAV_ACTIONS.set(items));
        let automatic = row()
            .justify_between()
            .flex_wrap()
            .child(text("每日自动上传").text_sm())
            .child(
                Switch::new("webdav-automatic")
                    .checked(self.webdav.automatic_draft)
                    .accessibility_label("WebDAV 每日自动上传")
                    .disabled(!editable)
                    .on_click(cx.listener(|ui, checked, _, cx| {
                        ui.webdav.automatic_draft = *checked;
                        cx.notify();
                    })),
            );
        #[cfg(test)]
        let automatic = automatic
            .on_children_prepainted(|items, _, _| super::render_tests::WEBDAV_SWITCH.set(items));
        let body = col().pt_3().border_t_1().border_color(p.line).gap_2()
            .child(text("WebDAV 云端备份").text_sm().font_weight(FontWeight::MEDIUM))
            .child(text("填写服务器上已存在的目录 URL；本程序不创建目录。配置单独由 Windows DPAPI 加密，导出配置不包含它。")
                .text_xs().text_color(p.muted))
            .child(text("服务器目录 URL").text_sm())
            .child(Input::new(&self.webdav.directory).aria_label("WebDAV 服务器目录 URL").disabled(!editable))
            .child(text("用户名").text_sm())
            .child(Input::new(&self.webdav.username).aria_label("WebDAV 用户名").disabled(!editable))
            .child(text("密码").text_sm())
            .child(Input::new(&self.webdav.password).aria_label("WebDAV 密码").disabled(!editable))
            .when_some(http_notice, |d, notice| d.child(text(notice).text_xs().text_color(p.amber)))
            .child(automatic)
            .child(text("开启并保存后，运行期间创建或复用当天的本地每日副本，再上传一次；失败每 5 分钟重试。关闭不影响手动上传和已有副本。")
                .text_xs().text_color(p.muted))
            .when(self.webdav.automatic(), |d| d.child(text(format!("自动上传的本地副本：{}", self.daily_backup.label()))
                .text_xs().text_color(if matches!(self.daily_backup, DailyBackup::Failed { .. }) { p.danger } else { p.muted })))
            .child(text(if dirty { "有未保存的 WebDAV 修改；尚未生效，退出会丢失。测试和上传均使用已保存配置。" }
                else if saved { "WebDAV 配置已保存；测试和上传使用此配置。" } else { "尚未保存有效的 WebDAV 网络配置。" })
                .text_xs().text_color(if dirty { p.amber } else { p.muted }))
            .when_some(self.webdav.load_error.clone(), |d, error| d.child(text(error).text_sm().text_color(p.danger)))
            .child(actions)
            .child(text(status.to_owned()).text_xs().text_color(if self.webdav.failed { p.danger } else { p.muted }))
            .child(text(format!("单个组件压缩前后均不超过 {} MiB，组件原文总量和本地备份包各不超过 {} MiB。上传限时 120 秒，先校验并复用或补传对象，再按条件发布清单。连接测试只确认目录可读。上传失败时保留本地备份，远端可能留有未发布的对象。",
                crate::backup_bundle::MAX_COMPONENT / (1024 * 1024), crate::backup_bundle::MAX_PACKAGE / (1024 * 1024)))
                .text_xs().text_color(p.muted));
        #[cfg(test)]
        let body = body
            .on_children_prepainted(|items, _, _| super::render_tests::WEBDAV_BOUNDS.set(items));
        body
    }

    fn webdav_blocked(&self, cx: &App) -> bool {
        self.preview || self.exiting || self.data_directory_gate(cx).backup_controls_blocked()
    }

    pub(in crate::ui) fn save_webdav(&mut self, cx: &mut Context<Self>) {
        if self.webdav_blocked(cx) || self.webdav.load_error.is_some() {
            return;
        }
        let config = self.webdav.draft(cx);
        match commit(&mut self.webdav.saved, config, |s| {
            crate::webdav::save(&store::dir(), s)
        }) {
            Ok(()) => {
                self.webdav.message = "WebDAV 配置已加密保存；连接尚未测试。".into();
                self.webdav.failed = false;
                self.webdav.retry = None;
            }
            Err(error) => {
                self.webdav.message = format!("WebDAV 设置未生效，已保留原配置：{error:#}");
                self.webdav.failed = true;
            }
        }
        cx.notify();
    }

    pub(in crate::ui) fn test_webdav(&mut self, cx: &mut Context<Self>) {
        if self.webdav_blocked(cx) || self.webdav.dirty(cx) || !self.webdav.network_ready() {
            return;
        }
        let Some(config) = self.webdav.saved.as_ref().map(|s| s.config.clone()) else {
            return;
        };
        self.webdav.busy = true;
        self.webdav.failed = false;
        let task = cx
            .background_executor()
            .spawn(async move { crate::webdav::test_connection(&config) });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |ui, cx| {
                ui.webdav.busy = false;
                ui.webdav.failed = result.is_err();
                ui.webdav.message = match result {
                    Ok(()) => "连接成功，已确认目录集合可读；写权限须通过上传确认。".into(),
                    Err(error) => format!("测试连接失败：{error:#}"),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::ui) fn backup_webdav(
        &mut self,
        daily: Option<jiff::civil::Date>,
        cx: &mut Context<Self>,
    ) {
        if self.webdav_blocked(cx)
            || !self.webdav.network_ready()
            || (daily.is_none() && self.webdav.dirty(cx))
        {
            return;
        }
        let Some(stored) = self.webdav.saved.clone() else {
            return;
        };
        let options = match self.backup_sync.options() {
            Ok(options) => options,
            Err(error) => {
                self.webdav.failed = true;
                self.webdav.message = format!("备份内容未能加载，未上传：{error:#}");
                cx.notify();
                return;
            }
        };
        self.webdav.busy = true;
        self.webdav.failed = false;
        let task = cx.background_executor().spawn(async move {
            let dir = store::dir();
            if daily.is_none() {
                crate::database::backup(&dir).context("创建 WebDAV 完整安全副本失败")?;
            }
            // 日历日的完整.db只作安全副本；新包永远读取本次一致快照和已保存选项。
            let loaded = crate::backup_bundle::capture(&dir, &options)?;
            let local = crate::backup_bundle::write(&dir, &loaded)?;
            let traffic =
                crate::webdav_sync::upload_bundle(&stored.config, &loaded).with_context(|| {
                    format!(
                        "上传未完成；本地包保留在 {}；未发布的远端对象可能保留，已有副本未删除",
                        local.display()
                    )
                })?;
            let name = format!(
                "新增{}个压缩对象，上传{}字节，下载{}字节",
                traffic.objects, traffic.uploaded, traffic.downloaded
            );
            let metadata = if let Some(day) = daily {
                let options_hash =
                    crate::backup_bundle::hash(&crate::backup_bundle::canonical(&options)?)?;
                Some((stored, day.to_string(), options_hash))
            } else {
                None
            };
            Ok::<_, anyhow::Error>((name, local, metadata))
        });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |ui, cx| {
                ui.webdav.busy = false;
                match result {
                    Ok((name, local, metadata)) => {
                        let mut config_changed = false;
                        let mut metadata_error = None;
                        if let Some((started, day, options_hash)) = metadata {
                            // 保存发生在 UI 状态串行更新中；用户并发保存的更新配置不会被旧快照覆盖。
                            match commit_daily_success(&mut ui.webdav.saved, &started, &day, &options_hash, |next| crate::webdav::save(&store::dir(), next)) {
                                Ok(true) => {},
                                Ok(false) => config_changed = true,
                                Err(error) => metadata_error = Some(format!("{error:#}")),
                                }
                        }
                        if let Some(error) = metadata_error {
                            if let Some(day) = daily { ui.webdav.retry = Some((day, Instant::now() + Duration::from_secs(300))); }
                            ui.webdav.message = format!("WebDAV 上传成功：{name}；每日成功记录保存失败，5 分钟后重试：{error}");
                            ui.webdav.failed = true;
                            ui.shared.lock().unwrap().log(ui.webdav.message.clone());
                        } else {
                            ui.webdav.retry = if config_changed {
                                daily_config_changed_retry(daily, Instant::now())
                            } else {
                                None
                            };
                            ui.webdav.message = if config_changed {
                                format!("WebDAV 上传成功：{name}；上传期间配置已更改，未覆盖新配置或将旧配置标记为每日成功；将在 5 分钟后重试。")
                            } else {
                                format!("WebDAV 上传成功：{name}；本地已校验副本：{}", local.display())
                            };
                            ui.webdav.failed = false;
                        }
                    }
                    Err(error) => {
                        ui.webdav.message = format!("WebDAV 备份失败：{error:#}");
                        ui.webdav.failed = true;
                        if let Some(day) = daily { ui.webdav.retry = Some((day, Instant::now() + Duration::from_secs(300))); }
                        ui.shared.lock().unwrap().log(ui.webdav.message.clone());
                    }
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(in crate::ui) fn check_webdav_daily(&mut self, now: Instant, cx: &mut Context<Self>) {
        // 独立 tick，即使本地备份已经 Done，也会在上传失败退避结束后重试。
        if self.webdav_blocked(cx) || !self.webdav.automatic() || !self.webdav.network_ready() {
            return;
        }
        let Ok(today) = crate::model::local_time()[..10].parse::<jiff::civil::Date>() else {
            return;
        };
        let Ok(options) = self.backup_sync.options() else {
            return;
        };
        let Ok(option_hash) =
            crate::backup_bundle::canonical(&options).and_then(|b| crate::backup_bundle::hash(&b))
        else {
            return;
        };
        let same_options = self
            .webdav
            .saved
            .as_ref()
            .is_some_and(|s| s.options_hash.as_deref() == Some(&option_hash));
        let due = if same_options {
            self.webdav.daily_due(today, now)
        } else {
            daily_due(
                self.webdav.automatic(),
                self.webdav.busy,
                None,
                self.webdav.retry,
                today,
                now,
            )
        };
        if local_day_ready(&self.daily_backup, today) && due {
            self.backup_webdav(Some(today), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        commit, commit_daily_success, daily_config_changed_retry, daily_due, local_day_ready,
        saved_automatic, saved_network_ready, Config, DailyBackup, Duration, Instant, Stored,
    };
    #[test]
    fn webdav_save_failure_preserves_effective_configuration() {
        let old = Config {
            directory: "https://example.test/old/".into(),
            password: "old-secret".into(),
            username: "user".into(),
            automatic: true,
        };
        let old_stored = Stored {
            config: old.clone(),
            last_success: Some("2026-12-16".into()),
            options_hash: Some("options-hash".into()),
        };
        let mut saved = Some(old_stored.clone());
        let next = Config {
            directory: "https://example.test/new/".into(),
            ..old.clone()
        };
        assert!(commit(&mut saved, next.clone(), |_| anyhow::bail!("disk full")).is_err());
        assert_eq!(saved.as_ref().unwrap().config, old);
        assert_eq!(
            saved.as_ref().unwrap().last_success.as_deref(),
            Some("2026-12-16")
        );
        assert_eq!(
            saved.as_ref().unwrap().options_hash.as_deref(),
            Some("options-hash")
        );
        commit(&mut saved, next.clone(), |_| Ok(())).unwrap();
        assert_eq!(saved.as_ref().unwrap().config, next);
        assert!(saved.as_ref().unwrap().options_hash.is_none());
        assert!(saved.unwrap().last_success.is_none());
    }

    #[test]
    fn daily_upload_success_does_not_replace_configuration_saved_during_upload() {
        let config_a = Config {
            directory: "https://a.example.test/backups/".into(),
            username: "alice".into(),
            password: "a-secret".into(),
            automatic: true,
        };
        let started = Stored {
            config: config_a.clone(),
            last_success: None,
            options_hash: None,
        };
        let day = "2026-12-17";

        // A → B：保存新凭据期间 A 的上传完成，A 的结果不能覆盖 B。
        let config_b_credentials = Config {
            username: "bob".into(),
            password: "b-secret".into(),
            ..config_a.clone()
        };
        let saved_b_credentials = Stored {
            config: config_b_credentials.clone(),
            last_success: None,
            options_hash: None,
        };
        let mut latest_credentials = Some(saved_b_credentials.clone());
        assert!(!commit_daily_success(
            &mut latest_credentials,
            &started,
            day,
            "hash-a",
            |_| panic!("mismatched config must not be saved")
        )
        .unwrap());
        let saved_b_credentials = latest_credentials.unwrap();
        assert_eq!(saved_b_credentials.config, config_b_credentials);
        assert!(saved_b_credentials.last_success.is_none());

        // 同理，服务器目录已变更时不得把 A 的成功记到 B，也不得带回 A 的目录。
        let config_b_server = Config {
            directory: "https://b.example.test/new/".into(),
            ..config_a
        };
        let saved_b_server = Stored {
            config: config_b_server.clone(),
            last_success: None,
            options_hash: None,
        };
        let mut latest_server = Some(saved_b_server.clone());
        assert!(
            !commit_daily_success(&mut latest_server, &started, day, "hash-a", |_| panic!(
                "mismatched config must not be saved"
            ))
            .unwrap()
        );
        let saved_b_server = latest_server.unwrap();
        assert_eq!(saved_b_server.config, config_b_server);
        assert!(saved_b_server.last_success.is_none());
    }

    #[test]
    fn daily_upload_success_merges_metadata_onto_matching_latest_configuration() {
        let config = Config {
            directory: "https://example.test/backups/".into(),
            username: "user".into(),
            password: "secret".into(),
            automatic: true,
        };
        let started = Stored {
            config: config.clone(),
            last_success: None,
            options_hash: None,
        };
        let latest = Stored {
            config: config.clone(),
            last_success: Some("2026-12-16".into()),
            options_hash: Some("previous-hash".into()),
        };

        let mut merged = Some(latest);
        assert!(commit_daily_success(
            &mut merged,
            &started,
            "2026-12-17",
            "today-hash",
            |_| Ok(())
        )
        .unwrap());
        let merged = merged.unwrap();
        assert_eq!(merged.config, config);
        assert_eq!(merged.last_success.as_deref(), Some("2026-12-17"));
        assert_eq!(merged.options_hash.as_deref(), Some("today-hash"));
    }

    #[test]
    fn daily_success_metadata_write_failure_keeps_latest_saved_value() {
        let config = Config {
            directory: "https://example.test/backups/".into(),
            username: "user".into(),
            password: "secret".into(),
            automatic: true,
        };
        let started = Stored {
            config: config.clone(),
            last_success: None,
            options_hash: None,
        };
        let latest = Stored {
            config,
            last_success: Some("2026-12-16".into()),
            options_hash: Some("previous-hash".into()),
        };
        let mut saved = Some(latest.clone());

        assert!(commit_daily_success(
            &mut saved,
            &started,
            "2026-12-17",
            "today-hash",
            |_| anyhow::bail!("disk full")
        )
        .is_err());
        let saved = saved.unwrap();
        assert_eq!(saved.config, latest.config);
        assert_eq!(saved.last_success, latest.last_success);
        assert_eq!(saved.options_hash, latest.options_hash);
    }

    #[test]
    fn legacy_http_remains_loaded_but_network_and_automatic_work_are_disabled() {
        let legacy = Stored {
            config: Config {
                directory: "http://legacy.example.test/backups/".into(),
                automatic: true,
                ..Default::default()
            },
            last_success: None,
            options_hash: None,
        };
        assert!(!saved_network_ready(Some(&legacy)));
        assert!(!saved_automatic(Some(&legacy)));
        assert!(!daily_due(
            saved_automatic(Some(&legacy)),
            false,
            None,
            None,
            jiff::civil::date(2026, 12, 17),
            Instant::now()
        ));

        let migrated = Stored {
            config: Config {
                directory: "https://legacy.example.test/backups/".into(),
                ..legacy.config.clone()
            },
            ..legacy
        };
        assert!(saved_network_ready(Some(&migrated)));
        assert!(saved_automatic(Some(&migrated)));
    }

    #[test]
    fn webdav_daily_retry_is_separate_from_local_done_and_scoped_to_date_and_config() {
        // 不需要窗口或输入实体的调度核心，同 UI 使用同一判定。
        let day = jiff::civil::date(2026, 12, 16);
        let next = jiff::civil::date(2026, 12, 17);
        let now = Instant::now();
        assert!(daily_due(true, false, None, None, day, now));
        assert!(!local_day_ready(&DailyBackup::Pending, day));
        assert!(!local_day_ready(&DailyBackup::Working, day));
        assert!(!local_day_ready(
            &DailyBackup::Failed {
                retry_at: now + Duration::from_secs(300)
            },
            day
        ));
        assert!(!local_day_ready(
            &DailyBackup::Done {
                day,
                created: true,
                check_at: now
            },
            next
        ));
        assert!(local_day_ready(
            &DailyBackup::Done {
                day,
                created: false,
                check_at: now
            },
            day
        ));
        assert!(!daily_due(true, true, None, None, day, now));
        assert!(!daily_due(false, false, None, None, day, now));
        assert!(!daily_due(true, false, Some("2026-12-16"), None, day, now));
        let retry = Some((day, now + Duration::from_secs(300)));
        assert!(!daily_due(
            true,
            false,
            None,
            retry,
            day,
            now + Duration::from_secs(299)
        ));
        assert!(daily_due(
            true,
            false,
            None,
            retry,
            day,
            now + Duration::from_secs(300)
        ));
        assert!(daily_due(true, false, Some("2026-12-16"), retry, next, now));
        // commit 更换配置清空成功日；同一天新目录也必须上传。
        assert!(daily_due(true, false, None, None, day, now));
    }

    #[test]
    fn configuration_change_after_daily_upload_defers_next_attempt() {
        let day = jiff::civil::date(2026, 12, 17);
        let now = Instant::now();
        let retry = daily_config_changed_retry(Some(day), now);

        // B has no A success metadata, but mismatch completion prevents a hot-loop tick.
        assert!(!daily_due(true, false, None, retry, day, now));
        assert!(!daily_due(
            true,
            false,
            None,
            retry,
            day,
            now + Duration::from_secs(299)
        ));
        assert!(daily_due(
            true,
            false,
            None,
            retry,
            day,
            now + Duration::from_secs(300)
        ));
    }
}
