//! 每日备份使用现有窗口定时器，隐藏到托盘后也继续检查本地日期。
use super::*;
use crate::ui::feature_host::{
    backups_page_view, restore_dialog_view, toggle_daily_backup, BackupsHost, RestoreDialogHandle,
};

fn restore_source_label(source: &crate::database::backups::RestoreSource) -> &'static str {
    match source {
        crate::database::backups::RestoreSource::Manual => "手动完整备份",
        crate::database::backups::RestoreSource::Daily => "每日完整备份",
    }
}

fn restore_summary(backup: &crate::database::backups::RestoreBackup) -> String {
    format!(
        "{} · {} · {} 条记录 · 中奖 {} 次 · {} 个账号",
        backup.date,
        restore_source_label(&backup.source),
        backup.records,
        backup.wins,
        backup.accounts
    )
}

impl LotteryApp {
    pub(super) fn backup_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let page = backups_page_view(self, cx);
        let enabled = page.daily_enabled;
        col()
            .pt_3()
            .border_t_1()
            .border_color(p.line)
            .gap_1()
            .child(
                row()
                    .justify_between()
                    .child(
                        text("每日自动备份")
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(
                        Switch::new("daily-backup")
                            .checked(enabled)
                            .accessibility_label("每日自动备份数据库")
                            .disabled(page.daily_toggle_disabled)
                            .tooltip("开启时立即检查当天的备份。关闭后保留已有副本。")
                            .on_click(cx.listener(move |ui, checked, _, cx| toggle_daily_backup(ui, *checked, cx))),
                    ),
            )
            .child(
                text("运行期间每天生成已保存内容的备份包，同时保留最近 7 份有效完整数据库安全副本。可选包不自动删除。")
                    .text_xs()
                    .text_color(p.muted),
            )
            .when(enabled, |d| {
                let color = if page.daily_failed {
                    p.amber
                } else {
                    p.muted
                };
                d.child(text(page.daily_label.clone()).text_xs().text_color(color))
            })
    }

    pub(super) fn restore_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let host = BackupsHost::new(cx.weak_entity());
        let reload = host.clone();
        let page = backups_page_view(self, cx);
        let disabled = page.restore_controls_disabled;
        col().pt_3().border_t_1().border_color(p.line).gap_2()
            .child(action_row().justify_between()
                .child(text("可用备份").text_sm().font_weight(FontWeight::MEDIUM))
                .child(Button::new("reload-backups").small().icon(IconName::RefreshCw)
                    .label(if page.restore_list_busy { "正在检查…" } else { "重新检查备份" })
                    .disabled(disabled || page.restore_list_busy)
                    .on_click(move |_, _, cx| reload.reload(cx))))
            .child(text("选择已校验的手动或每日完整副本。先预览数据统计，再通过第二步确认替换本机数据。")
                .text_xs().text_color(p.muted))
            .when(page.restore_list_busy, |d| d.child(text("正在检查有效备份…").text_sm().text_color(p.muted)))
            .when_some(page.restore_list_error.clone(), |d, message| d.child(text(message)
                .text_sm().text_color(p.danger)))
            .when(!page.restore_list_busy && page.restore_backups.is_empty() && page.restore_list_error.is_none(),
                |d| d.child(text("没有找到可恢复的完整有效副本。可先创建手动备份。")
                    .text_sm().text_color(p.muted)))
            .children(page.restore_backups.iter().map(|backup| {
                let id = backup.id.clone();
                let summary = restore_summary(backup);
                let title = format!("{} · {}", backup.date, restore_source_label(&backup.source));
                let host = host.clone();
                action_row().justify_between().flex_shrink_0().py_2().border_t_1().border_color(p.line)
                    .child(col().gap_1()
                        .child(text(title).text_sm().font_weight(FontWeight::MEDIUM))
                        .child(text(format!("{} 条记录 · 中奖 {} 次 · {} 个账号", backup.records, backup.wins, backup.accounts))
                            .text_xs().text_color(p.muted)))
                    .child(Button::new(format!("restore-backup-{}", backup.id)).small()
                        .label("预览副本").accessibility_label(format!("预览并恢复：{summary}"))
                        .disabled(disabled)
                        .on_click(move |_, window, cx| host.preview(id.clone(), window, cx)))
            }))
    }
}

// 弹窗通过共享状态反映预览、等待、替换与结束阶段；waiting/applying 时同时禁用关闭、键盘和遮罩退出。
// 错误或完成后只允许结束，重新恢复必须重新选择并复核，不能复用这次已结束的确认流程。
pub(in crate::ui) fn open_restore_dialog(
    host: BackupsHost,
    state: RestoreDialogHandle,
    window: &mut Window,
    cx: &mut App,
) {
    // 滚动句柄必须跨弹窗重绘复用，否则任何状态变化都会把长正文重置回顶部。
    let scroll = ScrollHandle::new();
    window.open_dialog(cx, move |dialog, window, cx| {
        // Snapshot current dialog state on each render; do not hold a borrow while building UI.
        let state = restore_dialog_view(&state);
        let preview = state.preview.clone();
        let locked = state.waiting || state.applying;
        let previewing = state.previewing;
        let done = state.done;
        let error = state.error.clone();
        let p = Palette::new(cx);
        let mut body = col().gap_3().text_sm().text_color(p.ink)
            .child(text(if previewing { "正在复核备份并读取统计…" } else { "恢复会替换本机的抽奖账本、相关勋章缓存和中奖跟进备注。" }))
            .child(text("自最近备份之后写入的参与记录、勋章缓存和跟进备注将丢失，且无法从本次恢复中找回。请确认副本日期与来源。")
                .text_color(p.amber));
        if let Some(backup) = &preview {
            body = body.child(div().rounded_lg().bg(p.soft).p_3().child(text(restore_summary(backup))));
        }
        if locked {
            body = body.child(text(if state.applying {
                "正在替换数据库并重新载入账本，请保持此窗口打开。"
            } else {
                "正在停止监控和后台写入任务；待所有写入结束后自动开始恢复。请保持此窗口打开。"
            }).text_color(p.accent));
        }
        if done {
            body = body.child(text("恢复完成。监控保持暂停，请核对本机数据后手动启动。")
                .text_color(p.green));
        }
        if let Some(message) = error.as_deref() {
            body = body.child(text(message.to_owned()).text_color(p.danger));
        }
        let mut actions = row().justify_end().flex_wrap().gap_2();
        if locked {
            actions = actions.child(Button::new("restore-in-progress").label("正在安全恢复…").disabled(true));
        } else if done || error.is_some() {
            let host = host.clone();
            actions = actions.child(Button::new("restore-finish").primary().label("完成")
                .on_click(move |_, window, cx| host.close_dialog(window, cx)));
        } else {
            let host_cancel = host.clone();
            actions = actions.child(Button::new("restore-cancel").ghost().label("取消")
                .on_click(move |_, window, cx| host_cancel.close_dialog(window, cx)));
            let host_confirm = host.clone();
            actions = actions.child(Button::new("restore-confirm").primary()
                .label("我已核对，确认恢复此副本")
                .disabled(preview.is_none() || previewing || error.is_some())
                .on_click(move |_, _, cx| host_confirm.confirm(cx)));
        }
        dialog.title("恢复数据库确认")
            .width((window.viewport_size().width * 0.9).min(px(640.)))
            .close_button(!locked)
            .keyboard(!locked)
            .overlay_closable(!locked)
            .child(dialog_scroll_area("restore-confirmation", &scroll, window.viewport_size().height * 0.5, body))
            .footer(actions)
    });
}
