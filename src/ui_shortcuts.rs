//! 主窗口的设置检索、退出保护与运行概况。
use super::*;

// 多个空白分隔词采用“全部命中”，每个词可以命中不同元数据字段或选项键/中文文案。
// 调用方将查询中的 ASCII 字母转小写；这里沿用字段原文匹配，不解析设置值或更改输入草稿。
pub(in crate::ui) fn matches_setting(def: &settings::SettingDef, query: &str) -> bool {
    let fields = [
        def.key,
        def.group,
        def.section.unwrap_or(""),
        def.label,
        def.help,
    ];
    query.split_whitespace().all(|word| fields.iter().any(|s|s.contains(word)) ||
        matches!(def.kind, SettingKind::Choice { options } if options.iter().any(|(key,label)|key.contains(word)||label.contains(word))))
}

// 定时恢复优先于运行时长；剩余分钟向上取整且至少显示一分钟，已运行时长则取完整分钟。
fn timer_text(started: Option<Instant>, resume: Option<Instant>, now: Instant) -> String {
    if let Some(at) = resume {
        format!(
            "{} 分钟后恢复",
            at.saturating_duration_since(now)
                .as_secs()
                .div_ceil(60)
                .max(1)
        )
    } else if let Some(at) = started {
        let mins = now.saturating_duration_since(at).as_secs() / 60;
        format!("已运行 {} 小时 {} 分", mins / 60, mins % 60)
    } else {
        "监控已暂停".into()
    }
}

impl LotteryApp {
    pub(super) fn searching_settings(&self, cx: &App) -> bool {
        self.changed_only
            || self.custom_only
            || !self.setting_search.read(cx).value().trim().is_empty()
    }
    pub(super) fn reset_setting_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setting_search
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.changed_only = false;
        self.custom_only = false;
        self.settings_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }
    // 无筛选时仅显示当前分类；进入搜索或任一开关后跨所有分类取交集，仍返回原定义索引。
    // “仅未保存”比较草稿与保存基线，“非默认值”比较编辑器原值与默认文本，两种条件含义不同。
    pub(super) fn setting_indices(&self, cx: &App) -> Vec<usize> {
        if !self.searching_settings(cx) {
            return settings::group_indices(self.setting_group);
        }
        let query = self.setting_search.read(cx).value().to_ascii_lowercase();
        settings::SETTINGS
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                if self.changed_only && !self.field_changed(i, cx) {
                    return None;
                }
                if self.custom_only
                    && match &self.editors[i] {
                        SettingEditor::Bool(v) => *v == (d.default == "true"),
                        SettingEditor::Choice(v) => v == d.default,
                        SettingEditor::Number(s) => s.read(cx).value().as_str() == d.default,
                        SettingEditor::Text(s) => s.read(cx).value().as_str() == d.default,
                    }
                {
                    return None;
                }
                matches_setting(d, &query).then_some(i)
            })
            .collect()
    }
    pub(super) fn setting_toolbar(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let toggle = |id: &'static str, label: &'static str, changed: bool, active: bool| {
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .toggled(active)
                .when(active, |b| {
                    b.bg(p.tint)
                        .text_color(p.accent)
                        .icon(IconName::CircleCheck)
                })
                .on_click(cx.listener(move |ui, _, _, cx| {
                    if changed {
                        ui.changed_only = !active;
                    } else {
                        ui.custom_only = !active;
                    }
                    ui.settings_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }))
        };
        row()
            .gap_1()
            .child(
                div().min_w_0().flex_1().child(
                    Input::new(&self.setting_search)
                        .aria_label("搜索所有设置")
                        .cleanable(true),
                ),
            )
            .child(toggle("unsaved-only", "仅未保存", true, self.changed_only))
            .child(toggle("custom-only", "非默认值", false, self.custom_only))
            .child(
                Button::new("reset-settings-search")
                    .small()
                    .ghost()
                    .label("重置筛选")
                    .disabled(!self.searching_settings(cx))
                    .on_click(cx.listener(|ui, _, w, cx| ui.reset_setting_search(w, cx))),
            )
    }
    // 有现存弹窗或中奖保存任务时先唤回窗口并等待处理，不用新的退出确认盖住尚未处理的草稿。
    // 表单和 JSON 同时有修改时不提供保存合并；单份草稿保存后必须确实清除脏标记才允许退出。
    pub(in crate::ui) fn confirm_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.exiting {
            return;
        }
        // 托盘也能发起退出。先让用户处理当前弹窗，尤其是可能保存失败的中奖备注。
        if !window.has_active_dialog(cx) && !self.claim_saving && !self.dirty && !self.json_dirty {
            self.request_exit(cx);
            return;
        }
        if let Some(native) = self.native {
            native.restore(window);
        }
        self.sync_visibility(window, cx);
        if window.has_active_dialog(cx) || self.claim_saving {
            return;
        }
        let owner = cx.weak_entity();
        let both = self.dirty && self.json_dirty;
        let json = self.json_dirty;
        window.open_dialog(cx, move |dialog, window, _| {
            let discard = owner.clone();
            let save = owner.clone();
            dialog
                .title("退出前处理未保存的修改")
                .width((window.viewport_size().width * 0.9).min(px(550.)))
                .child(text(if both {
                    "设置表单和高级 JSON 都有修改。请返回分别处理，或放弃两份草稿。"
                } else if json {
                    "高级 JSON 尚未应用。保存将替换当前配置。"
                } else {
                    "偏好设置有未保存的修改，是否先保存全部分类？"
                }))
                .footer(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("exit-back")
                                .label("返回编辑")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(Button::new("exit-discard").label("放弃并退出").on_click(
                            move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = discard.update(cx, |ui, cx| ui.request_exit(cx));
                            },
                        ))
                        .when(!both, |r| {
                            r.child(
                                Button::new("exit-save")
                                    .primary()
                                    .label(if json {
                                        "预览后退出"
                                    } else {
                                        "保存并退出"
                                    })
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let _ = save.update(cx, |ui, cx| {
                                            if json {
                                                ui.save_json(true, w, cx);
                                                return;
                                            } else {
                                                ui.save_settings(w, cx);
                                            }
                                            if !ui.dirty && !ui.json_dirty {
                                                ui.request_exit(cx);
                                            }
                                        });
                                    }),
                            )
                        }),
                )
        });
    }
    // 定时器同时推进到点恢复与托盘概况；只有没有运行器且未停止/退出时才消费定时恢复请求。
    // 托盘使用共享后台快照计数，前台文字仅在工作台可见且内容变化时刷新，避免无谓重绘。
    pub(in crate::ui) fn update_monitor_status(&mut self, now: Instant, cx: &mut Context<Self>) {
        if self.resume_at.is_some_and(|at| at <= now)
            && self.runner.is_none()
            && !self.exiting
            && !self.stopping
        {
            self.resume_at = None;
            self.start(cx);
        }
        let active = self.runner.is_some();
        let busy = self.stopping || self.exiting || self.restore.pending();
        let timer = timer_text(self.started_at, self.resume_at, now);
        if let Some(tray) = &self.tray {
            let state = self.shared.lock().unwrap();
            let live = state.rooms.iter().filter(|r| r.live == Some(1)).count();
            let connected = state.rooms.iter().filter(|r| r.connected).count();
            drop(state);
            let status = if self.exiting {
                "正在退出"
            } else if self.stopping {
                "正在暂停"
            } else if self.restore.pending() {
                "正在恢复记录"
            } else {
                &timer
            };
            let mut tip = format!("{status} · {} 个房间", self.config.rooms.len());
            if active {
                tip.push_str(&format!(" · 直播 {live} · 连接 {connected}"));
            }
            if self.dirty || self.json_dirty {
                tip.push_str(" · 有未保存修改");
            }
            self.desktop.set_summary(&tip);
            tray.set_status(
                &tip,
                active,
                busy || (!active
                    && (self.dirty || self.json_dirty || self.config.rooms.is_empty())),
                self.resume_at.is_some(),
            );
        }
        if !self.ui_suspended
            && self.page == Page::Dashboard
            && self.ui_preferences.dashboard.summary
            && self.timer_label != timer
        {
            self.timer_label = timer;
            cx.notify();
        }
    }
    // 今日统计会重置“全部记录”页保存的筛选及滚动位置，再通过统一导航进入，不改当前监控配置。
    pub(super) fn monitor_summary(&self, short: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let live = self.rooms.iter().filter(|r| r.live == Some(1)).count();
        let connected = self.rooms.iter().filter(|r| r.connected).count();
        let label = if self.stopping {
            "正在暂停".into()
        } else {
            timer_text(self.started_at, self.resume_at, Instant::now())
        };
        row()
            .flex_shrink_0()
            .gap_2()
            .text_xs()
            .text_color(p.muted)
            .child(text(label))
            .when(self.runner.is_some() || self.preview, |r| {
                r.child(text(format!("直播 {live} · 弹幕连接 {connected}")))
            })
            .when(self.resume_at.is_some(), |r| {
                r.child(
                    Button::new("cancel-resume")
                        .small()
                        .ghost()
                        .label("取消恢复")
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.resume_at = None;
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("today-records")
                    .small()
                    .ghost()
                    .ml_auto()
                    .text_color(p.accent)
                    .label(if short {
                        "今日统计"
                    } else {
                        "查看今日统计"
                    })
                    .tooltip("查看本地今天更新的记录、中奖次数和所得，会重置全部记录页筛选")
                    .disabled(self.preview || self.restore.pending() || self.exiting)
                    .on_click(cx.listener(|ui, _, w, cx| {
                        ui.saved_history[0] = (
                            crate::database::Query {
                                days: 1,
                                ..Default::default()
                            },
                            String::new(),
                            Default::default(),
                        );
                        ui.navigate(Page::History, w, cx);
                    })),
            )
    }
}
#[cfg(test)]
mod tests {
    use super::{matches_setting, settings, timer_text, Duration, Instant};
    #[test]
    fn search_settings_across_groups_and_sections() {
        let d = settings::SETTINGS
            .iter()
            .find(|d| d.key == "log_auto_scroll")
            .unwrap();
        assert!(matches_setting(d, "日志 auto_scroll"));
        assert!(!matches_setting(d, "auto_scroll 不存在的设置"));
    }
    #[test]
    fn monitor_counts_minutes_without_rounding_down_resume() {
        let now = Instant::now();
        assert_eq!(
            timer_text(Some(now), None, now + Duration::from_secs(3661)),
            "已运行 1 小时 1 分"
        );
        assert_eq!(
            timer_text(None, Some(now + Duration::from_secs(61)), now),
            "2 分钟后恢复"
        );
    }
}
