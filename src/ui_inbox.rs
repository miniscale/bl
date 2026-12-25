//! 只在本次运行中保留近期通知。沿用原始通知时间，避免系统渠道回退时重复记入。
use super::*;
use crate::notification::{Kind, Notice};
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
    fn matches(self, kind: Kind) -> bool {
        self == Self::All
            || self
                == match kind {
                    Kind::Win(_) => Self::Win,
                    Kind::LoginExpired
                    | Kind::Stopped(_)
                    | Kind::Failed(_)
                    | Kind::Verification(_) => Self::Attention,
                    Kind::Discovery(_) | Kind::RedDiscovery(_) | Kind::Joined(_) => Self::Lottery,
                    Kind::Live { .. } => Self::Live,
                }
    }
}

// 队列只保存在内存中，最近项在前；until 使用单调时钟，与电脑本地日期调整无关。
// 每个元组中的文字时间是首次收集时的本地展示时间，Notice 自身时间用于判断是否同一事件。
#[derive(Default)]
pub(in crate::ui) struct Inbox {
    entries: VecDeque<(String, Notice)>,
    until: Option<Instant>,
    unread: bool,
    category: Category,
    pending_clear: Vec<(Kind, Instant)>,
}
impl Inbox {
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
            for (i, (category, label)) in [
                (Category::All, "全部"),
                (Category::Win, "中奖"),
                (Category::Attention, "需关注"),
                (Category::Lottery, "活动"),
                (Category::Live, "开播"),
            ]
            .into_iter()
            .enumerate()
            {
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
                                    "清空全部".into()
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
