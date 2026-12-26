//! 直播间详情的主播信息与当前账号的勋章快照。只读取已加载的数据。
use super::*;
use crate::medal::Medal;
use gpui_kit::component::notification::Notification;

struct CopyFeedback;

fn copy_button(id: &'static str, field: &'static str, value: String) -> Button {
    let hint = format!("复制{field}：{value}");
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(IconName::Copy)
        .tooltip(hint)
        .accessibility_label(format!("复制{field}"))
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
            let copied = cx.read_from_clipboard().and_then(|item| item.text());
            let note = if copied.as_deref() == Some(value.as_str()) {
                Notification::success(format!("已复制{field}"))
            } else {
                Notification::warning("复制未确认，请重试")
            };
            window.push_notification(note.id::<CopyFeedback>(), cx);
        })
}

fn medal_label(medal: &Medal) -> String {
    let name = medal.medal_name.trim();
    let name = if name.is_empty() {
        "粉丝勋章"
    } else {
        name
    };
    format!("{name} Lv.{}", medal.level)
}

fn avatar(name: &str, source: Option<ImageSource>, live: bool, p: Palette) -> Div {
    let initial = name.chars().next().unwrap_or('播').to_string();
    let fallback = move || {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(p.tint)
            .text_color(p.accent)
            .text_lg()
            .font_weight(FontWeight::SEMIBOLD)
            .child(initial.clone())
            .into_any_element()
    };
    let content = match source {
        Some(source) => img(source)
            .size_full()
            .rounded_full()
            .object_fit(ObjectFit::Cover)
            .with_fallback(fallback)
            .into_any_element(),
        None => fallback(),
    };
    div()
        .size_10()
        .flex_shrink_0()
        .rounded_full()
        .border_2()
        .border_color(if live { p.green } else { p.line })
        .p(px(1.))
        .child(content)
}

pub(super) fn header(
    snapshot: &crate::model::RoomSnapshot,
    ui: Option<&LotteryApp>,
    live: &'static str,
    monitored: bool,
    pinned: bool,
    compact: bool,
    cx: &App,
) -> Div {
    let p = Palette::new(cx);
    let room = snapshot.id;
    let anchor = snapshot.anchor;
    let name = crate::model::host_name(&snapshot.name);
    let medal = ui.and_then(|app| app.linked_medal(anchor, room, cx));
    let image = ui.and_then(|app| {
        let uid = app.account_client.current()?.local_medal_uid()?;
        app.medal_panel
            .read(cx)
            .cached_host_image(uid, medal.as_ref()?)
    });
    let streaming = snapshot.live == Some(1);
    let title = row()
        .gap_1()
        .min_w_0()
        .child(
            text(name.to_owned())
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .when(!snapshot.name.trim().is_empty(), |r| {
            r.child(copy_button("host-copy-name", "主播名", name.to_owned()))
        })
        .child(badge(live, if streaming { p.green } else { p.muted }, p))
        .when(monitored, |r| r.child(badge("已监控", p.blue, p)))
        .when(pinned, |r| r.child(badge("已置顶", p.amber, p)))
        .when_some(medal.as_ref(), |r, medal| {
            r.child(
                div()
                    .min_w_0()
                    .max_w(rems(9.))
                    .truncate()
                    .rounded_md()
                    .px_1()
                    .text_xs()
                    .bg(p.tint)
                    .text_color(p.accent)
                    .child(medal_label(medal)),
            )
        });
    let url = format!("https://live.bilibili.com/{room}");
    let ids = row()
        .gap_1()
        .min_w_0()
        .text_xs()
        .text_color(p.muted)
        .when(anchor > 0, |r| {
            r.child(text(format!("UID {anchor}")).truncate().min_w_0())
                .child(copy_button("host-copy-uid", "主播 UID", anchor.to_string()))
        })
        .when(room > 0, |r| {
            r.child(text(format!("房间号 {room}")).truncate().min_w_0())
                .child(copy_button("host-copy-room", "房间号", room.to_string()))
                .child(copy_button("host-copy-link", "直播间链接", url.clone()).label("链接"))
        });
    row()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .rounded_lg()
        .bg(p.soft)
        .text_color(p.ink)
        .px_3()
        .py(if compact { rems(0.25) } else { rems(0.5) })
        .gap_2()
        .child(avatar(name, image, streaming, p))
        .child(col().min_w_0().flex_1().gap_0().child(title).child(ids))
        .child(
            Button::new("host-room-open")
                .small()
                .primary()
                .label("进入直播间")
                .disabled(room == 0)
                .tooltip("在浏览器中打开直播间")
                .on_click(move |_, _, cx| cx.open_url(&url)),
        )
        .child(
            Button::new("host-profile-open")
                .small()
                .icon(IconName::ExternalLink)
                .when(!compact, |b| b.label("个人主页"))
                .accessibility_label("打开主播个人主页")
                .tooltip("在浏览器中打开主播个人主页")
                .disabled(anchor == 0)
                .on_click(move |_, _, cx| {
                    cx.open_url(&format!("https://space.bilibili.com/{anchor}"))
                }),
        )
}

pub(super) fn medal_panel(
    snapshot: &crate::model::RoomSnapshot,
    ui: Option<&LotteryApp>,
    cx: &App,
) -> Option<Div> {
    let medal = ui?.linked_medal(snapshot.anchor, snapshot.id, cx)?;
    let p = Palette::new(cx);
    let day = crate::medal::beijing_day(crate::model::now());
    let mut panel = col().gap_1().p_2().rounded_lg().bg(p.soft).child(
        row()
            .gap_2()
            .child(icon(IconName::Gift).text_color(p.amber))
            .child(
                text(medal_label(&medal))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .when(medal.wearing, |r| r.child(badge("佩戴中", p.blue, p)))
            .child(badge(
                medal.light_label(),
                if medal.lit == Some(true) {
                    p.amber
                } else {
                    p.muted
                },
                p,
            )),
    );
    let meter = |label: &'static str, current: u64, target: u64, done: bool, color: Hsla| {
        let value = if target > 0 {
            format!("{current}/{target}")
        } else {
            format!("{current} · 上限未知")
        };
        let value = if done {
            format!("{value} · 已完成")
        } else {
            value
        };
        let ratio = if done {
            1.
        } else {
            (current as f32 / target.max(1) as f32).min(1.)
        };
        col()
            .gap_1()
            .text_xs()
            .child(
                row()
                    .justify_between()
                    .text_color(p.muted)
                    .child(label)
                    .child(div().text_color(color).child(value)),
            )
            .when(target > 0 || done, |c| {
                c.child(
                    div()
                        .w_full()
                        .h_1()
                        .rounded_full()
                        .bg(p.line)
                        .child(div().h_full().w(relative(ratio)).rounded_full().bg(color)),
                )
            })
    };
    panel = panel.child(meter(
        "亲密度",
        medal.intimacy,
        medal.next_intimacy,
        false,
        p.accent,
    ));
    if medal.wall_day == day {
        panel = panel.child(meter(
            "今日获取",
            medal.today_feed,
            medal.day_limit,
            false,
            p.green,
        ));
    } else {
        panel = panel.child(text("今日亲密度待刷新").text_xs().text_color(p.muted));
    }
    if medal.task_day == day && medal.detail_verified {
        for (label, task) in [
            ("今日点赞", &medal.tasks.like),
            ("今日观看", &medal.tasks.watch),
            ("今日弹幕", &medal.tasks.danmaku),
        ] {
            if let Some(task) = task {
                panel = panel.child(meter(label, task.current, task.target, task.done, p.blue));
            }
        }
    }
    Some(panel)
}
