//! 只在本次运行中保留近期通知。沿用原始通知时间，避免系统渠道回退时重复记入。
use super::*;
use crate::notification::Notice;
use std::collections::VecDeque;

/// 通知目标对应的操作文案。底部反馈和近期通知共用这一份，避免同一目标出现两套名称。
pub(super) fn notice_action_label(target: crate::notification::Target) -> &'static str {
    use crate::notification::Target;
    match target {
        Target::Room(_) => "打开直播间",
        Target::Record(_) => "查看记录",
        Target::Log(_) => "定位对应日志",
        Target::Settings => "打开通知设置",
        Target::Account => "打开账号与数据",
        Target::Medals => "查看勋章任务",
    }
}

// 队列只保存在内存中，最近项在前；until 使用单调时钟，与电脑本地日期调整无关。
// 每个元组中的文字时间是首次收集时的本地展示时间，Notice 自身时间用于判断是否同一事件。
#[derive(Default)]
pub(in crate::ui) struct Inbox {
    entries: VecDeque<(String, Notice)>,
    until: Option<Instant>,
    unread: bool,
}
impl Inbox {
    pub(in crate::ui) fn muted(&self) -> bool {
        // 这里只读标记；到期清理由 expire 或 collect 驱动，调用方不能把它当作实时钟比较。
        self.until.is_some()
    }
    pub(in crate::ui) fn expire(&mut self, now: Instant) -> bool {
        self.until.take_if(|at| *at <= now).is_some()
    }
    // 返回是否仍处于免打扰，供分发端决定渠道；免打扰期间仍收集通知并设置未读状态。
    // 同种通知且创建瞬间一致视为渠道回退的同一事件，不重复入队，也不重写首次展示时间。
    pub(in crate::ui) fn collect(&mut self, n: &Notice, now: Instant) -> bool {
        self.expire(now);
        if !self
            .entries
            .iter()
            .any(|(_, prev)| prev.kind == n.kind && prev.created_at() == n.created_at())
        {
            self.entries
                .push_front((crate::model::local_time(), n.clone()));
            self.entries.truncate(50);
            self.unread = true;
        }
        self.muted()
    }
}
impl LotteryApp {
    pub(super) fn inbox_button(&self, p: Palette, cx: &mut Context<Self>) -> Button {
        let muted = self.inbox.muted();
        Button::new("recent-notices")
            .ghost()
            .icon(IconName::Bell)
            .accessibility_label("近期通知与免打扰")
            .when(muted, |b| b.text_color(p.amber).bg(p.wash(p.amber)))
            .when(!muted && self.inbox.unread, |b| {
                b.text_color(p.accent).bg(p.tint)
            })
            .tooltip(if muted {
                "免打扰中，点击查看近期通知或恢复提醒"
            } else if self.inbox.unread {
                "有新通知，点击查看"
            } else {
                "近期通知与免打扰"
            })
            .disabled(self.preview || self.exiting)
            .on_click(cx.listener(|ui, _, w, cx| ui.show_inbox(w, cx)))
    }
    // 打开即清除当前未读标记；弹窗每次渲染从主实体读取队列，因此打开期间的新事件仍可出现。
    // 目标操作先关闭弹窗再导航，免打扰和清空只改变本次运行状态，不写入配置。
    fn show_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inbox.unread = false;
        cx.notify();
        let owner = cx.weak_entity();
        let scroll = ScrollHandle::new();
        window.open_dialog(cx, move |dialog, w, cx| {
            let Some(app) = owner.upgrade() else {
                return dialog;
            };
            let inbox = &app.read(cx).inbox;
            let p = Palette::new(cx);
            let muted = inbox.muted();
            let mut body = col().gap_2();
            if inbox.entries.is_empty() {
                body = body.child(text("本次运行暂时没有通知").text_color(p.muted));
            }
            for (i, (at, n)) in inbox.entries.iter().enumerate() {
                let target = n.kind.target();
                let owner = owner.clone();
                let label = notice_action_label(target);
                body =
                    body.child(
                        col()
                            .id(("entry", i))
                            .gap_1()
                            .p_2()
                            .rounded_lg()
                            .bg(p.soft)
                            .flex_shrink_0()
                            .child(
                                row()
                                    .gap_2()
                                    .child(text(at.clone()).text_xs().text_color(p.muted))
                                    .child(div().flex_1().min_w_0().child(
                                        text(n.title.clone()).font_weight(FontWeight::SEMIBOLD),
                                    ))
                                    .child(
                                        Button::new(("open-notice", i))
                                            .small()
                                            .link()
                                            .label(label)
                                            .accessibility_label(label)
                                            .on_click(move |_, w, cx| {
                                                w.close_dialog(cx);
                                                let _ = owner.update(cx, |ui, cx| {
                                                    ui.activate_notice(target, w, cx)
                                                });
                                            }),
                                    ),
                            )
                            .child(text(n.body.clone()).text_sm().text_color(p.muted)),
                    );
            }
            let clear = owner.clone();
            let toggle = owner.clone();
            let hint = if muted {
                "免打扰中，所有事件通知只在这里显示。"
            } else {
                "仅保留本次运行的最近 50 条事件通知。"
            };
            dialog
                .title("近期通知")
                .width((w.viewport_size().width * 0.9).min(px(580.)))
                .child(text(hint).text_sm().text_color(p.muted))
                .child(dialog_scroll_area(
                    "notice-scroll",
                    &scroll,
                    w.viewport_size().height * 0.5,
                    body,
                ))
                .footer(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("clear-inbox")
                                .ghost()
                                .label("清空列表")
                                .disabled(inbox.entries.is_empty())
                                .on_click(move |_, w, cx| {
                                    let _ = clear.update(cx, |ui, cx| {
                                        ui.inbox.entries.clear();
                                        ui.inbox.unread = false;
                                        cx.notify();
                                    });
                                    w.refresh();
                                }),
                        )
                        .child(
                            Button::new("mute-inbox")
                                .ml_auto()
                                .label(if muted {
                                    "恢复提醒"
                                } else {
                                    "免打扰 1 小时"
                                })
                                .on_click(move |_, w, cx| {
                                    let _ = toggle.update(cx, |ui, cx| {
                                        ui.inbox.until = (!muted)
                                            .then(|| Instant::now() + Duration::from_secs(3600));
                                        cx.notify();
                                    });
                                    w.refresh();
                                }),
                        )
                        .child(
                            Button::new("close-inbox")
                                .primary()
                                .label("关闭")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        ),
                )
        });
    }
}
#[cfg(test)]
mod tests {
    use super::{notice_action_label, Config, Duration, Inbox, Instant, View};
    use crate::notification::{enqueue, Kind, RecordId, Target};
    fn discovery(id: u64) -> Kind {
        Kind::Discovery(RecordId { uid: 1, room: 2, red: false, id })
    }
    #[test]
    fn silent_notices_remain_available_without_duplicate_fallback() {
        let now = Instant::now();
        let mut inbox = Inbox {
            until: Some(now + Duration::from_secs(3600)),
            ..Default::default()
        };
        let mut state = View::default();
        enqueue(
            &mut state,
            &Config::default(),
            Kind::LoginExpired,
            "提醒",
            "正文",
        );
        let n = state.notifications.pop_front().unwrap();
        assert!(inbox.collect(&n, now));
        assert!(!inbox.collect(&n, now + Duration::from_secs(3600)));
        assert_eq!(inbox.entries.len(), 1);
        for id in 1..60 {
            let mut item = n.clone();
            item.kind = discovery(id);
            inbox.collect(&item, now);
        }
        assert_eq!(inbox.entries.len(), 50);
        assert_eq!(inbox.entries[0].1.kind, discovery(59));
    }
    #[test]
    fn all_notice_actions_use_explicit_labels() {
        let key = RecordId { uid: 1, room: 2, red: true, id: 3 };
        assert_eq!(notice_action_label(Target::Room(2)), "打开直播间");
        assert_eq!(notice_action_label(Target::Record(key)), "查看记录");
        assert_eq!(notice_action_label(Target::Log(4)), "定位对应日志");
        assert_eq!(notice_action_label(Target::Settings), "打开通知设置");
        assert_eq!(notice_action_label(Target::Account), "打开账号与数据");
    }
}
