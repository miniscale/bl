//! 收件箱保留本次运行的完整通知；可选的按账号本地历史只保留固定类别、时间与已读状态。
use super::*;
use crate::notification::{Kind, Notice};
use std::collections::VecDeque;

#[path = "ui_notice_history.rs"]
mod history;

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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Category {
    #[default]
    All,
    Win,
    Attention,
    Lottery,
    Live,
}

impl Category {
    const OPTIONS: [(Self, &'static str); 5] = [
        (Self::All, "全部"),
        (Self::Win, "中奖"),
        (Self::Attention, "需关注"),
        (Self::Lottery, "活动"),
        (Self::Live, "开播"),
    ];

    fn includes(self, event: history::Event) -> bool {
        self == Self::All || self == event.category()
    }

    fn matches(self, kind: Kind) -> bool {
        self.includes(kind.into())
    }
}

// 队列只保存在内存中，最近项在前；until 使用单调时钟，与电脑本地日期调整无关。
// 每个元组中的文字时间是首次收集时的本地展示时间，Notice 自身时间用于判断是否同一事件。
#[derive(Default)]
pub(in crate::ui) struct Inbox {
    entries: VecDeque<(String, Notice)>,
    // 用户清空列表或旧项被挤出后，仍应识别同一次通知的迟到渠道回退。
    seen: VecDeque<(Kind, Instant)>,
    history: history::History,
    until: Option<Instant>,
    unread: bool,
    category: Category,
    pending_clear: Vec<(Kind, Instant)>,
}
impl Inbox {
    pub(in crate::ui) fn new(preview: bool) -> Self {
        Self {
            history: history::History::new(preview),
            ..Self::default()
        }
    }

    pub(in crate::ui) fn reset_account(&mut self) {
        let mut history = std::mem::take(&mut self.history);
        history.select(None);
        *self = Self {
            history,
            ..Self::default()
        };
    }

    pub(in crate::ui) fn set_account_uid(&mut self, uid: Option<u64>) {
        let uid = uid.filter(|&id| id > 0);
        if !self.history.available() || self.history.uid() == uid {
            return;
        }
        if self.history.uid().is_some() {
            self.reset_account();
        }
        if uid.is_some() {
            self.history.select(uid);
        }
    }

    pub(in crate::ui) fn poll_history(&mut self) -> bool {
        self.history.poll()
    }

    pub(in crate::ui) fn history_busy(&self) -> bool {
        self.history.busy()
    }

    fn remaining_minutes(&self, now: Instant) -> Option<u128> {
        self.until?
            .checked_duration_since(now)
            .filter(|d| !d.is_zero())
            .map(|d| d.as_nanos().div_ceil(60_000_000_000))
    }

    // 确认期间到达的新通知不属于这次清空范围。
    fn request_clear(&mut self) {
        self.pending_clear = self
            .entries
            .iter()
            .filter(|(_, n)| self.category.matches(n.kind))
            .map(|(_, n)| (n.kind, n.created_at()))
            .collect();
    }

    fn confirm_clear(&mut self) {
        let keys = std::mem::take(&mut self.pending_clear);
        self.entries
            .retain(|(_, n)| !keys.contains(&(n.kind, n.created_at())));
        if self.entries.is_empty() {
            self.unread = false;
        }
    }

    pub(in crate::ui) fn muted(&self) -> bool {
        // 这里只读标记；到期清理由 expire 或 collect 驱动，调用方不能把它当作实时钟比较。
        self.until.is_some()
    }
    pub(in crate::ui) fn expire(&mut self, now: Instant) -> bool {
        self.seen
            .retain(|&(_, at)| !crate::notification::expired(at));
        self.until.take_if(|at| *at <= now).is_some()
    }
    // 返回是否仍处于免打扰，供分发端决定渠道；免打扰期间仍收集通知并设置未读状态。
    // 同种通知且创建瞬间一致视为渠道回退的同一事件，不重复入队，也不重写首次展示时间。
    pub(in crate::ui) fn collect(&mut self, n: &Notice, now: Instant) -> bool {
        self.expire(now);
        let key = (n.kind, n.created_at());
        if !self.seen.contains(&key) {
            self.seen.push_front(key);
            self.seen.truncate(512);
            let at = crate::model::local_time();
            self.history.capture(n.kind, &at);
            self.entries.push_front((at, n.clone()));
            self.entries.truncate(50);
            self.unread = true;
        }
        self.muted()
    }
}
impl LotteryApp {
    pub(super) fn notice_history_view(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let history = &self.inbox.history;
        let p = Palette::new(cx);
        let owner = cx.weak_entity();
        let mut content = col()
            .child(tool_title("通知历史"))
            .child(text("通知历史仅保存通知类别、发生时间和已读状态；标题、正文、账号标识及日志不会写入。")
                .text_sm().text_color(p.muted));
        content = content.child(
            row().flex_wrap().gap_2().items_center()
                .child(Button::new("history-enabled").label(if history.snapshot.as_ref().is_some_and(|s| s.enabled) { "已开启" } else { "已关闭" })
                    .disabled(self.preview || history.uid().is_none() || history.locked() || history.error.is_some() || history.snapshot.is_none())
                    .on_click(cx.listener(|ui, _, _, cx| { ui.inbox.history.toggle(); cx.notify(); })))
                .child(Button::new("history-read-all").label("全部标为已读")
                    .disabled(history.locked() || history.error.is_some() || history.snapshot.is_none())
                    .on_click(cx.listener(|ui, _, _, cx| { ui.inbox.history.mark_read(None); cx.notify(); })))
                .child(Button::new("history-clear").label(if history.pending_clear.is_some() { "确认清空" } else { "清空历史" })
                    .disabled(history.locked() || history.error.is_some() || history.snapshot.as_ref().is_none_or(|s| s.entries.is_empty()))
                    .on_click(cx.listener(|ui, _, _, cx| { ui.inbox.history.clear(ui.inbox.history.pending_clear.is_some()); cx.notify(); })))
        );
        if self.preview {
            content = content.child(text("示例预览不会读取或写入通知历史。").text_color(p.muted));
        } else if history.uid().is_none() {
            content = content.child(
                text("账号标识尚未初始化；打开账号相关页面或开始监控后自动加载历史。")
                    .text_color(p.muted),
            );
        } else if let Some(error) = history.error {
            content = content.child(text(error).text_color(p.danger));
        } else if history.snapshot.is_none() {
            content = content.child(text("正在读取通知历史…").text_color(p.muted));
        } else if history.snapshot.as_ref().is_some_and(|s| !s.enabled) {
            content = content.child(
                text("历史记录已关闭。开启后新通知将按类别、时间和已读状态保存。")
                    .text_color(p.muted),
            );
        } else if let Some(snapshot) = &history.snapshot {
            let mut filters = row().gap_1().flex_wrap();
            for (i, (category, label)) in Category::OPTIONS.into_iter().enumerate() {
                let count = snapshot
                    .entries
                    .iter()
                    .filter(|e| category.includes(e.event))
                    .count();
                let select = owner.clone();
                filters = filters.child(
                    Button::new(("history-filter", i))
                        .small()
                        .ghost()
                        .label(format!("{label} {count}"))
                        .toggled(history.category == category)
                        .on_click(move |_, w, cx| {
                            let _ = select.update(cx, |ui, cx| {
                                ui.inbox.history.category = category;
                                ui.inbox.history.pending_clear = None;
                                ui.tools_scroll.set_offset(Default::default());
                                cx.notify();
                            });
                            w.refresh();
                        }),
                );
            }
            content = content.child(filters);
            let visible = snapshot
                .entries
                .iter()
                .filter(|e| history.category.includes(e.event));
            let mut rows = col().gap_2();
            let mut any = false;
            for entry in visible {
                any = true;
                let serial = entry.serial;
                let next_read = !entry.read;
                let select = owner.clone();
                rows = rows.child(
                    row()
                        .gap_3()
                        .p_2()
                        .rounded_lg()
                        .bg(p.soft)
                        .flex_shrink_0()
                        .child(text(entry.at.clone()).text_xs().text_color(p.muted))
                        .child(text(entry.event.label()).flex_1())
                        .child(
                            text(if entry.read { "已读" } else { "未读" })
                                .text_color(if entry.read { p.muted } else { p.accent }),
                        )
                        .child(
                            Button::new(("history-read", serial))
                                .small()
                                .link()
                                .label(if entry.read {
                                    "标为未读"
                                } else {
                                    "标为已读"
                                })
                                .disabled(history.locked() || history.error.is_some())
                                .on_click(move |_, w, cx| {
                                    let _ = select.update(cx, |ui, cx| {
                                        ui.inbox.history.mark_read(Some((serial, next_read)));
                                        cx.notify();
                                    });
                                    w.refresh();
                                }),
                        ),
                );
            }
            if !any {
                rows = rows.child(text("此分类暂无通知历史。").text_color(p.muted));
            }
            content = content.child(rows);
        }
        col().flex_1().min_h_0().child(scroll_area(
            "notice-history-scroll",
            &self.tools_scroll,
            content,
        ))
    }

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
        self.inbox.category = Category::All;
        self.inbox.pending_clear.clear();
        cx.notify();
        let owner = cx.weak_entity();
        let scroll = ScrollHandle::new();
        window.open_dialog(cx, move |dialog, w, cx| {
            let Some(app) = owner.upgrade() else {
                return dialog;
            };
            let inbox = &app.read(cx).inbox;
            let p = Palette::new(cx);
            let mut filters = row().gap_1().flex_wrap();
            for (i, (category, label)) in Category::OPTIONS.into_iter().enumerate() {
                let count = inbox
                    .entries
                    .iter()
                    .filter(|(_, n)| category.matches(n.kind))
                    .count();
                let select = owner.clone();
                let handle = scroll.clone();
                filters = filters.child(
                    Button::new(("notice-filter", i))
                        .small()
                        .ghost()
                        .label(format!("{label} {count}"))
                        .toggled(category == inbox.category)
                        .when(category == inbox.category, |b| {
                            b.bg(p.tint).text_color(p.accent)
                        })
                        .on_click(move |_, w, cx| {
                            let _ = select.update(cx, |ui, cx| {
                                ui.inbox.category = category;
                                ui.inbox.pending_clear.clear();
                                handle.set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            });
                            w.refresh();
                        }),
                );
            }
            let mut body = col().gap_2();
            let mut visible = inbox
                .entries
                .iter()
                .enumerate()
                .filter(|(_, (_, n))| inbox.category.matches(n.kind))
                .peekable();
            let empty = visible.peek().is_none();
            if empty {
                body = body.child(
                    text(if inbox.entries.is_empty() {
                        "本次运行暂时没有通知"
                    } else {
                        "此分类暂无通知，可切换到「全部」查看其他消息"
                    })
                    .text_color(p.muted),
                );
            }
            for (i, (at, n)) in visible {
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
            let cancel = owner.clone();
            let history = owner.clone();
            let confirming = !inbox.pending_clear.is_empty();
            let remaining = inbox.remaining_minutes(Instant::now());
            let mut mute = row().gap_1().flex_wrap().items_center().child(
                text(remaining.map_or_else(
                    || "免打扰".to_string(),
                    |m| format!("免打扰剩余约 {m} 分钟，通知仍保留"),
                ))
                .text_sm()
                .text_color(p.muted),
            );
            for (minutes, label) in [
                (0usize, "恢复提醒"),
                (15, "15 分钟"),
                (60, "1 小时"),
                (240, "4 小时"),
            ] {
                if (minutes == 0) != remaining.is_some() {
                    continue;
                }
                let toggle = owner.clone();
                mute = mute.child(
                    Button::new(("mute-inbox", minutes))
                        .small()
                        .label(label)
                        .on_click(move |_, w, cx| {
                            let _ = toggle.update(cx, |ui, cx| {
                                ui.inbox.until = (minutes > 0).then(|| {
                                    Instant::now() + Duration::from_secs(minutes as u64 * 60)
                                });
                                cx.notify();
                            });
                            w.refresh();
                        }),
                );
            }
            dialog
                .title("近期通知 · 本次运行最近 50 条")
                .width((w.viewport_size().width * 0.9).min(px(580.)))
                .child(mute)
                .child(filters)
                .child(dialog_scroll_area(
                    "notice-scroll",
                    &scroll,
                    w.viewport_size().height * 0.42,
                    body,
                ))
                .footer(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("clear-inbox")
                                .ghost()
                                .label(if confirming {
                                    format!("确认清空 {} 条", inbox.pending_clear.len())
                                } else if inbox.category == Category::All {
                                    "清空本次".into()
                                } else {
                                    "清空此分类".into()
                                })
                                .disabled(empty && !confirming)
                                .on_click(move |_, w, cx| {
                                    let _ = clear.update(cx, |ui, cx| {
                                        if confirming {
                                            ui.inbox.confirm_clear();
                                        } else {
                                            ui.inbox.request_clear();
                                        }
                                        cx.notify();
                                    });
                                    w.refresh();
                                }),
                        )
                        .when(confirming, |footer| {
                            footer.child(Button::new("cancel-clear-inbox").label("取消").on_click(
                                move |_, w, cx| {
                                    let _ = cancel.update(cx, |ui, cx| {
                                        ui.inbox.pending_clear.clear();
                                        cx.notify();
                                    });
                                    w.refresh();
                                },
                            ))
                        })
                        .when(!confirming, |footer| {
                            footer.child(
                                Button::new("open-notice-history")
                                    .label("通知历史")
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let _ = history.update(cx, |ui, cx| {
                                            if !ui.preview && !ui.exiting {
                                                ui.tools_tab = 8;
                                                ui.tools_scroll.set_offset(Default::default());
                                                ui.navigate(Page::Tools, w, cx);
                                            }
                                        });
                                    }),
                            )
                        })
                        .child(
                            Button::new("close-inbox")
                                .ml_auto()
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
    use super::{notice_action_label, Category, Config, Duration, Inbox, Instant, View};
    use crate::notification::{enqueue, Kind, RecordId, Target};
    fn discovery(id: u64) -> Kind {
        Kind::Discovery(RecordId {
            uid: 1,
            room: 2,
            red: false,
            id,
        })
    }
    #[test]
    fn categories_partition_notices() {
        use Category::*;
        let key = RecordId {
            uid: 1,
            room: 2,
            red: true,
            id: 3,
        };
        for (kind, expected) in [
            (Kind::Win(key), Win),
            (Kind::LoginExpired, Attention),
            (Kind::Stopped(1), Attention),
            (Kind::Failed(key), Attention),
            (Kind::Verification(key), Attention),
            (discovery(1), Lottery),
            (Kind::RedDiscovery(key), Lottery),
            (Kind::Joined(key), Lottery),
            (
                Kind::Live {
                    source: 1,
                    room: 2,
                    anchor: 3,
                },
                Live,
            ),
        ] {
            assert!(All.matches(kind));
            for category in [Win, Attention, Lottery, Live] {
                assert_eq!(category.matches(kind), category == expected);
            }
        }
    }

    #[test]
    fn clear_keeps_other_categories_and_incoming_notices() {
        let now = Instant::now();
        let mut inbox = Inbox::default();
        let mut state = View::default();
        enqueue(
            &mut state,
            &Config::default(),
            Kind::LoginExpired,
            "提醒",
            "正文",
        );
        let mut n = state.notifications.pop_front().unwrap();
        inbox.collect(&n, now);
        n.kind = discovery(1);
        inbox.collect(&n, now);
        inbox.category = Category::Lottery;
        inbox.request_clear();
        assert_eq!(inbox.entries.len(), 2);
        n.kind = discovery(2);
        inbox.collect(&n, now);
        inbox.confirm_clear();
        assert_eq!(inbox.entries.len(), 2);
        assert_eq!(inbox.entries[0].1.kind, discovery(2));
        assert_eq!(inbox.entries[1].1.kind, Kind::LoginExpired);
        assert!(inbox.unread);
        inbox.category = Category::All;
        inbox.request_clear();
        inbox.confirm_clear();
        assert!(inbox.entries.is_empty() && !inbox.unread);
    }

    #[test]
    fn remaining_mute_minutes_round_up_until_expiry() {
        let now = Instant::now();
        for minutes in [15, 60, 240] {
            let end = now + Duration::from_secs(minutes * 60);
            let mut inbox = Inbox {
                until: Some(end),
                ..Default::default()
            };
            assert_eq!(inbox.remaining_minutes(now), Some(minutes.into()));
            assert_eq!(
                inbox.remaining_minutes(end - Duration::from_millis(1)),
                Some(1)
            );
            assert_eq!(inbox.remaining_minutes(end), None);
            assert!(inbox.expire(end));
            assert!(!inbox.muted());
        }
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
        let key = RecordId {
            uid: 1,
            room: 2,
            red: true,
            id: 3,
        };
        assert_eq!(notice_action_label(Target::Room(2)), "打开直播间");
        assert_eq!(notice_action_label(Target::Record(key)), "查看记录");
        assert_eq!(notice_action_label(Target::Log(4)), "定位对应日志");
        assert_eq!(notice_action_label(Target::Settings), "打开通知设置");
        assert_eq!(notice_action_label(Target::Account), "打开账号与数据");
    }
}
