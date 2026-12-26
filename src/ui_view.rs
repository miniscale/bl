//! GPUI 主窗口渲染树：导航、工作台、参与记录、账号及设置表单。
//!
//! 按展示快照组织页面，处理导航、滚动位置和弹窗交互。配置保存与监控启停交给主窗口的状态管理方法。
use super::*;
use crate::room_filter::{self, Connection, Live, RoomFilter};
use gpui_kit::{
    assets::IconName,
    component::checkbox::Checkbox,
    component::menu::{DropdownMenu, PopupMenuItem},
    component::tooltip::Tooltip,
};

use crate::ui_layout::{self, Palette};
use crate::ui_scroll::{dialog_scroll_area, scroll_area};

#[path = "ui_about.rs"]
mod about;
#[path = "ui_backup_sync.rs"]
pub(super) mod backup_sync;
#[path = "ui_backups.rs"]
pub(super) mod backups;
#[path = "ui_claims.rs"]
pub(super) mod claims;
#[path = "ui_convenience.rs"]
mod convenience;
#[path = "ui_history_tools.rs"]
mod history_tools;
#[path = "ui_import.rs"]
pub(super) mod import;
#[path = "ui_inbox.rs"]
pub(super) mod inbox;
#[path = "ui_log_center.rs"]
pub(super) mod log_center;
#[path = "ui_medal_batch.rs"]
mod medal_batch;
#[path = "ui_presets.rs"]
mod presets;
#[path = "ui_red_alerts.rs"]
pub(super) mod red_alerts;
#[path = "ui_red_scope.rs"]
mod red_scope;
#[path = "ui_room_center.rs"]
mod room_center;
#[path = "ui_room_groups.rs"]
mod room_groups;
#[path = "ui_room_history.rs"]
mod room_history;
#[path = "ui_room_host.rs"]
mod room_host;
#[path = "ui_room_records.rs"]
mod room_records;
#[path = "ui_room_stats.rs"]
mod room_stats;
#[path = "ui_shortcuts.rs"]
pub(super) mod shortcuts;
#[path = "ui_storage.rs"]
mod storage;
#[path = "ui_trends.rs"]
mod trends;
#[path = "ui_webdav.rs"]
pub(super) mod webdav;

#[cfg(test)]
#[path = "ui_render_tests.rs"]
mod render_tests;

#[cfg(test)]
#[path = "ui_live_time_tests.rs"]
mod live_time_tests;

#[cfg(test)]
#[path = "ui_room_detail_tests.rs"]
mod room_detail_tests;

#[track_caller]
pub(super) fn text(value: impl Into<SharedString>) -> Stateful<Div> {
    let value = value.into();
    let caller = std::panic::Location::caller();
    // 辅助函数可能在没有独立键值父元素的环境中生成多个标签。
    // 将调用位置和文本一起纳入元素身份，降低不同无障碍标签共用身份的风险。
    let id: SharedString = format!("label:{}:{}:{}", caller.file(), caller.line(), value).into();
    selectable_label(id, value)
}

fn selectable_label(id: impl Into<ElementId>, value: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(value.clone())
        .cursor_text()
        .child(gpui_kit::base::SelectableText::new("content", value))
}
fn icon(name: IconName) -> Icon {
    Icon::new(name).size_4()
}
pub(super) fn row() -> Div {
    div().flex().items_center().gap_3()
}
/// 操作按钮按内容取宽，空间不足时整项换行，避免被外层纵向布局拉满。
pub(super) fn action_row() -> Div {
    row().flex_wrap().gap_2()
}
fn col() -> Div {
    div().flex().flex_col().gap_3()
}
// 进度提示不参与布局，避免汇总换行或分页栏位移。
fn page_progress(label: &'static str, p: Palette) -> Div {
    div()
        .absolute()
        .top_2()
        .right_4()
        .child(badge(label, p.accent, p))
}
pub(super) fn section_heading(name: IconName, title: &'static str, p: Palette) -> Div {
    row()
        .gap_2()
        .text_color(p.ink)
        .child(
            div()
                .flex_shrink_0()
                .p_2()
                .rounded_lg()
                .bg(p.tint)
                .text_color(p.accent)
                .child(icon(name)),
        )
        .child(text(title).font_weight(FontWeight::SEMIBOLD))
}
fn room_time_text(label: String, p: Palette) -> Div {
    // 开播时间始终位于独立列并保持单行；列宽按字号缩放，不折行占用相邻列。
    #[cfg(test)]
    let sample = label.clone();
    let label = div()
        .whitespace_nowrap()
        .child(text(label).text_xs().text_color(p.muted));
    #[cfg(test)]
    let label = label.on_children_prepainted(move |bounds, _, _| {
        if live_time_tests::ACTIVE.get() {
            live_time_tests::TEXT.with_borrow_mut(|samples| samples.push((sample.clone(), bounds)));
        }
    });
    label
}

fn room_title_text(label: String, p: Palette) -> Div {
    #[cfg(test)]
    let sample = label.clone();
    let label = div()
        .flex_1()
        .min_w_0()
        .child(text(label).truncate().flex_1().min_w_0().text_color(p.ink));
    #[cfg(test)]
    let label = label.on_children_prepainted(move |bounds, _, _| {
        if live_time_tests::ACTIVE.get() {
            live_time_tests::TEXT.with_borrow_mut(|samples| samples.push((sample.clone(), bounds)));
        }
    });
    label
}

fn room_header_row(header: Div) -> Div {
    #[cfg(test)]
    let header = header.on_children_prepainted(|bounds, _, _| {
        if live_time_tests::ACTIVE.get() {
            live_time_tests::HEADER.with_borrow_mut(|samples| *samples = bounds);
        }
    });
    header
}

/// Room snapshot timestamps are already formatted in the system's local zone by the engine.
/// Resolve them in that same zone; a missing/ambiguous/future value must not imply a duration.
fn room_live_duration(live: Option<u64>, live_time: Option<&str>, now: u64) -> Option<String> {
    let zone = jiff::tz::TimeZone::try_system().ok()?;
    room_live_duration_in(live, live_time, now, &zone)
}

fn room_live_duration_in(
    live: Option<u64>,
    live_time: Option<&str>,
    now: u64,
    zone: &jiff::tz::TimeZone,
) -> Option<String> {
    let seconds = live_seconds(live, live_time, now, zone)?;
    Some(duration_text(seconds))
}

fn live_seconds(
    live: Option<u64>,
    live_time: Option<&str>,
    now: u64,
    zone: &jiff::tz::TimeZone,
) -> Option<u64> {
    if live != Some(1) {
        return None;
    }
    let raw = live_time?;
    let local = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M:%S", raw).ok()?;
    if local.strftime("%Y-%m-%d %H:%M:%S").to_string() != raw {
        return None;
    }
    let started = zone
        .to_ambiguous_timestamp(local)
        .unambiguous()
        .ok()?
        .as_second();
    let now = i64::try_from(now).ok()?;
    if started <= 0 || started > now {
        return None;
    }
    u64::try_from(now - started).ok()
}

fn duration_text(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = seconds % 86_400 / 3_600;
    let minutes = seconds % 3_600 / 60;
    if days > 0 {
        format!("{days} 天 {hours} 小时 {minutes} 分钟")
    } else if hours > 0 {
        format!("{hours} 小时 {minutes} 分钟")
    } else if minutes > 0 {
        format!("{minutes} 分钟")
    } else {
        "不足 1 分钟".to_owned()
    }
}

fn room_detail_line(
    label: &'static str,
    value: impl Into<SharedString>,
    p: Palette,
) -> Stateful<Div> {
    let value = value.into();
    #[cfg(test)]
    let sample = format!("{label}={value}");
    let line = row()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .hover(|style| style.bg(p.soft))
        .child(
            div()
                .w(rems(5.))
                .flex_shrink_0()
                .text_color(p.muted)
                .child(text(label)),
        )
        .child(div().min_w_0().flex_1().child(text(value)));
    #[cfg(test)]
    let line = line.on_children_prepainted(move |_, _, _| {
        if room_detail_tests::ACTIVE.get() {
            room_detail_tests::DETAIL_LINES.with_borrow_mut(|lines| lines.push(sample.clone()));
        }
    });
    // GPUI 依靠稳定的行 ID 保存悬浮状态，移入和移出时才能及时重绘。
    line.id(format!("room-detail-field-{label}"))
}

fn detail_action(label: impl Into<SharedString>, button: impl IntoElement) -> Div {
    let _label = label.into();
    let result = div().flex_shrink_0().child(button);
    #[cfg(test)]
    let result = {
        let sample = _label.to_string();
        result.on_children_prepainted(move |bounds, _, _| {
            if room_detail_tests::ACTIVE.get() {
                if let Some(bounds) = bounds.first() {
                    room_detail_tests::DETAIL_ACTIONS
                        .with_borrow_mut(|items| items.push((sample.clone(), *bounds)));
                    if sample == "关闭" {
                        room_detail_tests::CLOSE.set(Some(*bounds));
                    }
                }
            }
        })
    };
    result
}

/// Render the current account's known red-packet and draw activities for the room.
/// The activity index is a read-only projection; clicking an item opens the existing
/// record detail so status, skip reason and follow-up actions stay in one place.
fn room_activity_panel(
    ui: &LotteryApp,
    room: u64,
    p: Palette,
    owner: WeakEntity<LotteryApp>,
) -> Option<Div> {
    let activity = ui.activity.get(room)?;
    let uid = ui.account_client.cached_uid().filter(|&id| id != 0)?;
    if activity.active.first().is_some_and(|key| key.uid != uid) {
        return None;
    }
    let now = crate::model::now();
    let summary = activity.summary(now);
    let total = activity.active.len();
    let keys = activity.active.iter().take(6).copied().collect::<Vec<_>>();
    let rows = {
        let state = ui.shared.lock().unwrap_or_else(|error| error.into_inner());
        keys.iter()
            .filter(|key| key.uid == uid && key.room == room)
            .filter_map(|key| key.find(&state.records))
            .filter(|record| !record.terminal() && record.end > now)
            .map(|record| crate::lottery_display::record_row(record, now))
            .collect::<Vec<_>>()
    };
    let mut panel = col()
        .gap_1()
        .child(section_heading(IconName::Gift, "当前活动", p))
        .child(
            div()
                .rounded_lg()
                .bg(p.soft)
                .p_2()
                .text_xs()
                .text_color(p.muted)
                .child(text(summary)),
        );
    for (index, item) in rows.into_iter().enumerate() {
        let remaining = item.record.end.saturating_sub(now);
        let label = format!("{} · {:02}:{:02} · {}", item.kind_label, remaining / 60,
            remaining % 60, item.short_status());
        let target = owner.clone();
        let key = crate::record::RecordId::new(&item.record);
        let mut entry = col().gap_1().child(
            row().gap_2().flex_wrap().child(Button::new(("room-activity-record", index))
                .small()
                .label(label)
                .tooltip(format!("查看记录 #{} · {}", key.id, item.record.display_title()))
                .on_click(move |_, window, cx| {
                    let _ = target.update(cx, |ui, cx| {
                        if ui.preview || ui.exiting || ui.ui_suspended
                            || ui.data_directory_gate(cx).restore_pending_or_busy()
                            || ui.account_client.cached_uid() != Some(key.uid) {
                            return;
                        }
                        window.close_dialog(cx);
                        ui.activate_notice(crate::notification::Target::Record(key), window, cx);
                    });
                })).child(text(item.record.display_title().to_owned()).flex_1().min_w_0().truncate()),
        );
        if item.record.kind == "red"
            && item.record.status == "skipped"
            && !item.record.detail.trim().is_empty()
        {
            let reason = item.record.detail.trim().to_owned();
            let mut explanation = match reason.as_str() {
                "仅监控，自动参与未开启" => {
                    "当前只记录红包，不会自动提交参与。".to_owned()
                }
                "已过滤需要关注的抽奖" => "当前设置会跳过要求关注的红包。".to_owned(),
                "已过滤需要粉丝团的红包" => {
                    "当前设置会跳过粉丝团红包；不会自动付费入团。".to_owned()
                }
                "奖品名称命中排除关键词" => {
                    "红包名称或奖池内容命中了排除关键词。".to_owned()
                }
                "奖品名称未命中仅参与关键词" => {
                    "红包名称或奖池内容没有命中允许关键词。".to_owned()
                }
                "剩余时间低于参与门槛" => "红包剩余时间低于你设定的参与门槛。".to_owned(),
                "红包需要付费，已跳过"
                | "红包费用字段非零，已跳过"
                | "红包需要购买，已跳过"
                | "红包提示需要付费" => {
                    "已确认为收费或需购买，不提供绕过方式；请核对官方活动说明。".to_owned()
                }
                "未满足粉丝团资格，已跳过" | "粉丝团资格未确认或参与条件未知" => {
                    "粉丝团资格未确认或不满足，不能根据勋章状态推断资格。".to_owned()
                }
                _ => "参与检查未通过".to_owned(),
            };
            let setting = match reason.as_str() {
                "仅监控，自动参与未开启" => Some("自动参与免费红包"),
                "已过滤需要关注的抽奖" => Some("跳过需关注的抽奖"),
                "已过滤需要粉丝团的红包" => Some("跳过需粉丝团的红包"),
                "奖品名称命中排除关键词" => Some("奖品排除关键词"),
                "奖品名称未命中仅参与关键词" => Some("仅参与这些关键词"),
                "剩余时间低于参与门槛" => Some("参与所需最短剩余时间"),
                _ => None,
            };
            if let Some(setting) = setting {
                let target = owner.clone();
                let Some(def) = settings::SETTINGS.iter().find(|d| d.label.starts_with(setting)) else {
                    panel = panel.child(entry.child(text(explanation).text_xs().text_color(p.muted)));
                    continue;
                };
                entry = entry.child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(text(explanation.clone()).text_xs().text_color(p.muted))
                        .child(
                            Button::new(("room-red-skip-setting", index))
                                .small()
                                .label("查看相关设置")
                                .on_click(move |_, window, cx| {
                                    let _ = target.update(cx, |ui, cx| {
                                        if ui.preview || ui.exiting || ui.ui_suspended
                                            || ui.data_directory_gate(cx).restore_pending_or_busy()
                                            || ui.account_client.cached_uid() != Some(key.uid) {
                                            return;
                                        }
                                        window.close_dialog(cx);
                                        ui.reset_setting_search(window, cx);
                                        ui.setting_group = def.group;
                                        ui.setting_search.update(cx, |input, cx| {
                                            input.set_value(def.key, window, cx)
                                        });
                                        ui.navigate(Page::Settings, window, cx);
                                    });
                                }),
                        ),
                );
            } else {
                explanation.push_str(&format!("（{reason}）"));
                entry = entry.child(text(explanation).text_xs().text_color(p.muted));
            }
        }
        panel = panel.child(entry);
    }
    if total > 6 {
        panel = panel.child(
            text(format!("另有 {} 项活动未展开", total - 6))
                .text_xs()
                .text_color(p.muted),
        );
    }
    Some(panel)
}

/// Prefer the latest published room snapshot over the row that was rendered before a page change.
/// A confirmed anchor is the stable identity; unverified rows are matched by their configured source.
fn current_room_snapshot(
    seed: &crate::model::RoomSnapshot,
    rooms: &[crate::model::RoomSnapshot],
    configured: &[u64],
) -> Option<crate::model::RoomSnapshot> {
    if seed.anchor > 0 {
        rooms
            .iter()
            .filter(|room| room.anchor == seed.anchor && configured.contains(&room.source))
            .min_by_key(|room| (room.source != seed.source, room.id != seed.id))
            .cloned()
    } else {
        rooms
            .iter()
            .find(|room| room.source == seed.source && configured.contains(&room.source))
            .cloned()
    }
}

/// Medal data remains the fallback source when the room monitor has no usable observation.
/// A matching snapshot may be present but incomplete (for example, pending/cleared live state),
/// so only its known values should replace the medal-wall seed.
fn medal_room_snapshot(
    seed: &crate::model::RoomSnapshot,
    rooms: &[crate::model::RoomSnapshot],
    configured: &[u64],
) -> crate::model::RoomSnapshot {
    let mut snapshot =
        current_room_snapshot(seed, rooms, configured).unwrap_or_else(|| seed.clone());
    if snapshot.id == 0 {
        snapshot.id = seed.id;
    }
    if snapshot.anchor == 0 {
        snapshot.anchor = seed.anchor;
    }
    if snapshot.name.is_empty() {
        snapshot.name.clone_from(&seed.name);
    }
    if snapshot.title.is_empty() && (snapshot.live.is_none() || snapshot.live == seed.live) {
        snapshot.title.clone_from(&seed.title);
    }
    if snapshot.live.is_none() {
        snapshot.live = seed.live;
        snapshot.live_time.clone_from(&seed.live_time);
    }
    snapshot
}

// 只修正详情展示，不回写监控、任务或历史。磁盘缓存没有本轮采样时间，不能覆盖实时状态。
fn reconcile_detail_live(
    snapshot: &mut crate::model::RoomSnapshot,
    wall: &crate::medal::Medal,
    recent: Option<crate::api::RoomRead>,
) {
    if snapshot.anchor == 0
        || snapshot.anchor != wall.anchor
        || snapshot.id == 0
        || snapshot.id != wall.room
    {
        return;
    }
    let monitor = recent.filter(|r| r.anchor == wall.anchor && r.room == wall.room);
    let fresh_wall = wall
        .live_at
        .is_some_and(|at| at.elapsed() < crate::api::READ_TTL && monitor.is_none_or(|r| at > r.at))
        && wall.live.is_some();
    let live = if fresh_wall {
        wall.live
    } else {
        monitor.map(|r| r.live)
    };
    if live.is_some() && live != snapshot.live {
        snapshot.live = live;
        snapshot.live_time = None;
        snapshot.title.clear();
        if fresh_wall {
            snapshot.title.clone_from(&wall.room_title);
        }
    }
}

// 每次打开时只聚焦一次正文，避免默认选中第一个操作（例如置顶）。
// 后续重绘保留用户通过 Tab 选中的控件，正文自身不增加 Tab 停靠点。
fn detail_content_focus() -> impl Fn(&mut Window, &mut App) -> FocusHandle {
    let initial = std::cell::OnceCell::new();
    move |window, cx| {
        initial
            .get_or_init(|| {
                let handle = cx.focus_handle();
                handle.focus(window, cx);
                handle
            })
            .clone()
    }
}

/// 只由这次打开的详情持有；关闭时取消排队或在途的 GET，迟到结果也不会写入新窗口。
struct RoomAudience {
    label: RefCell<SharedString>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for RoomAudience {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn audience_target(snapshot: &RoomSnapshot, network_enabled: bool) -> Option<(u64, u64)> {
    (network_enabled && snapshot.live == Some(1) && snapshot.id > 0 && snapshot.anchor > 0)
        .then_some((snapshot.id, snapshot.anchor))
}

fn load_room_audience(
    snapshot: &RoomSnapshot,
    network_enabled: bool,
    api: Option<crate::api::Api>,
    window: &mut Window,
    cx: &mut Context<LotteryApp>,
) -> Option<Rc<RoomAudience>> {
    let (room, anchor) = audience_target(snapshot, network_enabled)?;
    let state = Rc::new(RoomAudience {
        label: RefCell::new("获取中…".into()),
        stop: Default::default(),
    });
    let stop = state.stop.clone();
    let task = cx.background_executor().spawn(async move {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let count = runtime.block_on(crate::api::Api::room_online_count(api, stop, room, anchor));
        runtime.shutdown_timeout(Duration::from_secs(1));
        count.ok()
    });
    let target = Rc::downgrade(&state);
    window
        .spawn(cx, async move |cx| {
            let count = task.await;
            if let Some(target) = target.upgrade() {
                *target.label.borrow_mut() = match count {
                    Some(count) => format!("{count} 人（打开时）").into(),
                    None => "暂不可用".into(),
                };
                let _ = cx.update(|window, _| window.refresh());
            }
        })
        .detach();
    Some(state)
}

fn open_room_detail(
    snapshot: crate::model::RoomSnapshot,
    connection: Connection,
    audience: Option<Rc<RoomAudience>>,
    stream_times: Option<crate::model::StreamTimes>,
    medal: Option<(u64, u64, u64)>,
    lease: Option<data_reads::Lease>,
    window: &mut Window,
    cx: &mut Context<LotteryApp>,
) {
    let owner = cx.entity().downgrade();
    let scroll = ScrollHandle::new();
    let center = room_center::Center::new(&snapshot, window, cx);
    let history = room_history::load_room_history(
        snapshot.id,
        medal
            .map(|(_, anchor, _)| anchor)
            .or((snapshot.anchor > 0).then_some(snapshot.anchor)),
        lease,
        window,
        cx,
    );
    #[cfg(test)]
    if room_detail_tests::ACTIVE.get() {
        room_detail_tests::SCROLL.set(Some(scroll.clone()));
    }
    let content_focus = detail_content_focus();
    window.open_dialog(cx, move |dialog, window, cx| {
        let focus = content_focus(window, cx);
        let p = Palette::new(cx);
        // 清空标签会删除整条记录，不能回退到打开详情时的旧值。
        let app = owner.upgrade();
        let ui = app.as_ref().map(|app| app.read(cx));
        let elapsed = center.elapsed(crate::model::now());
        let duration = elapsed.map(duration_text);
        let source = snapshot.source;
        let monitored = ui.is_some_and(|ui| ui.config.rooms.contains(&source));
        let notice = ui.is_some_and(|ui| ui.config.live_notice_rooms.contains(&source));
        let label = ui.and_then(|ui| ui.ui_preferences.room_labels.get(&source));
        let pinned = label.is_some_and(|v| v.pinned);
        let live = match snapshot.live {
            Some(1) => "直播中",
            Some(2) => "轮播中",
            Some(0) => "未开播",
            _ => "待确认",
        };
        let title = if snapshot.title.is_empty() {
            "—"
        } else {
            &snapshot.title
        };
        let note = label
            .map(|entry| entry.note.as_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("—");
        let group = label
            .map(|entry| entry.group.as_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("—");
        let mut number = room_detail_line("房间号", snapshot.id.to_string(), p);
        if let Some((uid, anchor, room)) = medal {
            let target = owner.clone();
            let action = if monitored {
                "定位到直播列表"
            } else {
                "加入直播列表"
            };
            number = number.child(detail_action(
                action,
                Button::new("detail-monitor-room")
                    .small()
                    .label(action)
                    .on_click(move |_, window, cx| {
                        let _ = target.update(cx, |ui, cx| {
                            ui.add_medal_room_to_monitor(uid, anchor, room, !monitored, window, cx)
                        });
                    }),
            ));
        }
        let mut pin = room_detail_line("置顶", if pinned { "已置顶" } else { "未置顶" }, p);
        let mut reminder =
            room_detail_line("开播提醒", if notice { "已开启" } else { "未开启" }, p);
        let mut grouping = room_detail_line("分组", group, p);
        if monitored {
            let target = owner.clone();
            let action = if pinned {
                "取消置顶"
            } else {
                "快速置顶"
            };
            pin = pin.child(detail_action(
                action,
                Switch::new("detail-toggle-pin")
                    .checked(pinned)
                    .accessibility_label(action)
                    .tooltip(action)
                    .on_click(move |_, window, cx| {
                        let _ = target.update(cx, |ui, cx| {
                            let current = ui
                                .ui_preferences
                                .room_labels
                                .get(&source)
                                .cloned()
                                .unwrap_or_default();
                            let result = ui.save_room_label(
                                source,
                                &current.group,
                                &current.note,
                                !current.pinned,
                            );
                            ui.report(
                                result,
                                if current.pinned {
                                    "已取消置顶"
                                } else {
                                    "已置顶"
                                },
                                cx,
                            );
                            ui.refresh(window, cx);
                        });
                    }),
            ));
            let target = owner.clone();
            let action = if notice {
                "关闭开播提醒"
            } else {
                "开启开播提醒"
            };
            reminder = reminder.child(detail_action(
                action,
                Switch::new("detail-live-notice")
                    .checked(notice)
                    .accessibility_label(action)
                    .tooltip(action)
                    .on_click(move |_, window, cx| {
                        let _ =
                            target.update(cx, |ui, cx| ui.toggle_live_notice(source, window, cx));
                    }),
            ));
            let target = owner.clone();
            grouping = grouping.child(detail_action(
                "编辑分组和备注",
                Button::new("detail-edit-label")
                    .small()
                    .label("编辑分组和备注")
                    .on_click(move |_, window, cx| {
                        let _ = target.update(cx, |ui, cx| ui.edit_room_label(source, window, cx));
                    }),
            ));
        }
        let font = cx.theme().font_size;
        let viewport = window.viewport_size();
        let width = (font * 68.).min(viewport.width * 0.94);
        let compact = viewport.height < font * 37. || width < font * 58.;
        let height = (viewport.height * 0.92 - font * if compact { 13. } else { 15. })
            .max(font * 11.)
            .min(font * 26.);
        let host = room_host::header(&snapshot, ui, live, monitored, pinned, compact, cx);
        let summary = history.borrow().summary.clone();
        let details = dialog_scroll_area(
            "room-detail-scroll",
            &scroll,
            height,
            col()
                .gap_1()
                .child(section_heading(IconName::Radio, "直播信息", p))
                .child(number)
                .child(room_detail_line("完整标题", title.to_owned(), p))
                .child(room_detail_line("直播状态", live, p))
                .when_some(audience.as_ref(), |details, audience| {
                    details.child(room_detail_line(
                        "在线人数",
                        audience.label.borrow().clone(),
                        p,
                    ))
                })
                .child(room_detail_line("连接状态", connection.label(), p))
                .child(room_detail_line(
                    "开播时间",
                    if snapshot.live == Some(1) {
                        snapshot.live_time.as_deref().unwrap_or("未知")
                    } else {
                        "—"
                    },
                    p,
                ))
                .child(room_detail_line(
                    "开播时长",
                    duration.as_deref().unwrap_or("未知"),
                    p,
                ))
                .children(ui.and_then(|ui| room_activity_panel(ui, snapshot.id, p, owner.clone())))
                .child(section_heading(IconName::Settings2, "监控设置", p))
                .child(pin)
                .child(reminder)
                .child(grouping)
                .child(room_detail_line("备注", note, p))
                .children(room_host::medal_panel(&snapshot, ui, cx))
                .child(room_history::summary_panel(
                    &history,
                    Some(owner.clone()),
                    snapshot.id,
                    cx,
                )),
        );
        let left = col()
            .gap_1()
            .min_h_0()
            .text_sm()
            .text_color(p.ink)
            .child(details.flex_1().min_h_0());
        let content = row()
            .items_stretch()
            .w_full()
            .h(height)
            .gap_3()
            .child(left.w_0().min_w_0().flex_1())
            .child(
                center
                    .panel(
                        &history,
                        owner.clone(),
                        snapshot.id,
                        medal
                            .map(|(_, anchor, _)| anchor)
                            .or((snapshot.anchor > 0).then_some(snapshot.anchor)),
                        stream_times,
                        snapshot.live == Some(1),
                        &summary,
                        cx,
                    )
                    .w(width * 0.48)
                    .flex_none(),
            );
        #[cfg(test)]
        let content = content.on_children_prepainted(|items, _, _| {
            if room_detail_tests::ACTIVE.get() {
                room_detail_tests::DETAIL_COLUMNS.with_borrow_mut(|columns| *columns = items);
            }
        });
        let dialog = dialog.title("直播间详情").width(width).child(
            col()
                .track_focus(&focus)
                .gap_2()
                .child(host)
                .child(room_center::overview(elapsed, &summary, compact, p))
                .child(content),
        );
        let actions = row()
            .justify_end()
            .when_some(std::num::NonZeroU64::new(snapshot.id), |r, id| {
                let target = owner.clone();
                r.child(
                    Button::new("room-detail-logs")
                        .small()
                        .icon(IconName::Search)
                        .label("查询相关日志")
                        .tooltip("以房间号为关键词搜索历史日志")
                        .disabled(ui.is_none_or(|app| app.preview || app.log_center.busy()))
                        .on_click(move |_, window, cx| {
                            let _ =
                                target.update(cx, |app, cx| app.search_record_logs(id, window, cx));
                        }),
                )
            })
            .child(detail_action(
                "关闭",
                Button::new("close-room-detail")
                    .small()
                    .label("关闭")
                    .accessibility_label("关闭直播间详情")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            ));
        #[cfg(test)]
        let dialog = dialog.entrance(gpui_kit::component::dialog::DialogEntrance::None);
        dialog.child(actions)
    });
}

impl LotteryApp {
    /// Resolve room observations here; editable settings are read on each dialog render.
    pub(super) fn show_room_detail(
        &self,
        seed: crate::model::RoomSnapshot,
        connection: Connection,
        medal: Option<(u64, u64, u64)>,
        lease: Option<data_reads::Lease>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut snapshot = {
            let shared = self
                .shared
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if medal.is_some() {
                medal_room_snapshot(&seed, &shared.rooms, &self.config.rooms)
            } else {
                current_room_snapshot(&seed, &shared.rooms, &self.config.rooms).unwrap_or(seed)
            }
        };
        let api = self.account_client.current();
        let stream_times = api
            .as_ref()
            .filter(|api| !api.expired())
            .and_then(|api| {
                let uid = api.local_medal_uid()?;
                let (owner, anchor, room) = medal.unwrap_or((uid, snapshot.anchor, snapshot.id));
                if owner != uid || anchor == 0 {
                    return None;
                }
                let wall = self
                    .medal_panel
                    .read(cx)
                    .room_detail_medal(uid, anchor, room)?;
                reconcile_detail_live(&mut snapshot, &wall, api.recent_room(anchor, room));
                Some(wall.stream_times)
            });
        let connection = room_filter::RoomFilter::default()
            .rows(
                std::slice::from_ref(&snapshot),
                self.runner.is_some() || self.preview,
                "",
            )
            .first()
            .map_or(connection, |row| row.connection);
        let audience = load_room_audience(
            &snapshot,
            !self.preview && !self.exiting && !self.ui_suspended,
            api,
            window,
            cx,
        );
        open_room_detail(
            snapshot,
            connection,
            audience,
            stream_times,
            medal,
            lease,
            window,
            cx,
        );
    }
}

/// 直播间表格列宽，单位 rem（随字号缩放）。
/// 标题与开播时间始终各占独立列；可用宽度不足时只压缩列宽，不把标题和时间并回同一格。
#[derive(Clone, Copy)]
struct RoomColumns {
    host: f32,
    time: f32,
    live: f32,
    connection: f32,
    ops: f32,
    row_height: f32,
    toolbar_labels: bool,
}

impl RoomColumns {
    /// 顶部栏标签与完整列宽需要约 48rem；最小窗口配合最大字号时可用宽度约 40rem，此时只压缩列宽。
    fn for_available(available_rem: f32, compact_layout: bool) -> Self {
        let row_height = if compact_layout { 2.5 } else { 3. };
        if available_rem >= 48. {
            Self {
                host: 10.,
                time: 11.,
                live: 4.25,
                connection: 3.25,
                ops: 8.5,
                row_height,
                toolbar_labels: true,
            }
        } else {
            Self {
                host: 7.5,
                time: 9.5,
                live: 3.75,
                connection: 2.75,
                ops: 8.25,
                row_height,
                toolbar_labels: false,
            }
        }
    }

    /// 扣除行内左右留白（px_3 + pr_5 共 2rem）和 5 个 gap_2 后，标题列还能分到的宽度。
    #[cfg(test)]
    fn title_width(self, available_rem: f32) -> f32 {
        available_rem
            - (self.host + self.time + self.live + self.connection + self.ops)
            - 2.
            - 5. * 0.5
    }
}
const RECORD_MISSING_MESSAGE: &str = "当前记录中找不到这场抽奖，已打开全部记录";
fn feedback_action(target: Option<crate::notification::Target>) -> &'static str {
    match target {
        Some(target) => inbox::notice_action_label(target),
        None => "全屏查看运行动态",
    }
}
/// 使用点击时的账本快照定位记录。待参与筛选与目标不一致时改为全部，确保目标可见。
fn resolve_record_notice(
    key: crate::notification::RecordId,
    rows: &[crate::ledger::Record],
    now: u64,
    current_filter: PendingFilter,
) -> (Option<crate::ledger::Record>, RecordPage, PendingFilter) {
    let Some(row) = key.find(rows) else {
        return (None, RecordPage::History, current_filter);
    };
    let page = crate::lottery_display::record_destination(row, now);
    let filter = match page {
        RecordPage::Pending(target) if target != current_filter => PendingFilter::All,
        _ => current_filter,
    };
    (Some(row.clone()), page, filter)
}
fn card(p: Palette) -> Div {
    p.panel_frame(col()).p_5()
}

pub(super) fn form_panel(p: Palette) -> Div {
    card(p).flex_shrink_0().px_4().py_1().gap_0()
}

pub(super) fn form_row(id: impl Into<ElementId>, p: Palette) -> Stateful<Div> {
    row()
        .id(id)
        .w_full()
        .flex_shrink_0()
        .py_3()
        .px_2()
        .gap_4()
        .hover(move |s| s.bg(p.soft).rounded_lg())
}

#[track_caller]
pub(super) fn tool_title(title: &'static str) -> Stateful<Div> {
    text(title).text_base().font_weight(FontWeight::SEMIBOLD)
}

// GPUI 的 overflow_hidden 只裁矩形。固定视口四边内缩，滚动到半行时也不侵入圆角。
// XL 半径为 0.75rem，矩形顶点的最小内缩为 0.75 × (1 - 1/√2) ≈ 0.22rem。
const LIST_INSET_REM: f32 = 0.25;
fn list_frame(panel: Div, p: Palette) -> Div {
    p.panel_frame(panel)
        .relative()
        .p(rems(LIST_INSET_REM))
        .gap_0()
        .overflow_hidden()
}

// 最后绘制在固定面板上，而不是给首末数据行设圆角：半行滚出视口时也保持弧线。
// 绝对定位画布位于 1px 边框内，不参与布局和鼠标命中，透明中心保留列表内容。
fn list_corner_mask(p: Palette) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let rem = window.rem_size();
            let radius = (rem * 0.75 - px(1.))
                .min(bounds.size.width * 0.5)
                .min(bounds.size.height * 0.5);
            if radius > px(0.) {
                window.paint_quad(
                    outline(bounds, p.panel, Default::default())
                        .corner_radii(radius)
                        .border_widths((rem * LIST_INSET_REM).min(radius)),
                );
            }
        },
    )
    .absolute()
    .inset_0()
}
#[track_caller]
fn badge(label: impl Into<SharedString>, color: Hsla, p: Palette) -> Div {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .bg(p.wash(color))
        .text_color(color)
        .font_weight(FontWeight::MEDIUM)
        .text_xs()
        .child(text(label))
}
fn empty(title: &'static str, body: &'static str, name: IconName, p: Palette) -> Div {
    col()
        .w_full()
        .items_center()
        .justify_center()
        .py_5()
        .px_4()
        .text_center()
        .gap_2()
        .child(p.empty_icon(name))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(text(title)))
        .child(div().text_sm().text_color(p.muted).child(text(body)))
}
fn detail_body(entry: &RecordRow, p: Palette) -> Div {
    let title = entry.record.display_title();
    let title = if title.is_empty() {
        entry.kind_label.clone()
    } else {
        title.to_owned()
    };
    col()
        .w_full()
        .gap_1()
        .text_sm()
        .text_color(p.ink)
        .child(
            row()
                .p_3()
                .mb_1()
                .bg(p.soft)
                .rounded_lg()
                .items_start()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text(title)),
                )
                .child(badge(
                    entry.status_label,
                    LotteryApp::record_color(entry, p),
                    p,
                )),
        )
        .children(entry.detail_fields().into_iter().map(|(label, value)| {
            row()
                .id(label)
                .items_start()
                .gap_2()
                .px_2()
                .py_1()
                .flex_shrink_0()
                .rounded_md()
                .hover(move |s| s.bg(p.soft))
                .child(
                    div()
                        .w(rems(5.))
                        .flex_shrink_0()
                        .text_color(p.muted)
                        .child(text(label)),
                )
                .child(div().flex_1().min_w_0().child(text(value)))
        }))
}

fn log_detail_row(
    item: Stateful<Div>,
    p: Palette,
    action: String,
    button: Button,
    open: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let button_open = open.clone();
    // 调用方已绑定详情行焦点，由 GPUI 合成点击，不截获子按钮的 Enter/Space。
    item.role(Role::Button)
        .aria_label(action)
        .cursor_pointer()
        .hover(|style| style.bg(p.soft))
        .focus_visible(move |style| style.border_color(p.muted))
        .on_click(move |event, window, cx| {
            if crate::ui::detail_click(event, window, cx) {
                open(window, cx);
            }
        })
        .child(button.on_click(move |_, window, cx| {
            cx.stop_propagation();
            button_open(window, cx);
        }))
}

// 列表可能只显示筛选后的部分事件。拼接详情时回到完整的实时快照，才能找到同次请求的其他阶段。
fn show_log_detail(
    selected: &LogEntry,
    owner: &Entity<LotteryApp>,
    window: &mut Window,
    cx: &mut App,
) {
    let rows = &owner.read(cx).logs;
    let detail: SharedString = if selected.request.is_none() {
        data::live_log(selected, &owner.read(cx).shared)
            .into_owned()
            .into()
    } else {
        data::log_detail(selected, rows).into()
    };
    let response =
        data::log_response(selected, rows).map(|json| SharedString::from(json.to_owned()));
    let request_template = data::log_request_template(selected, rows).map(SharedString::from);
    let title = if selected.request.is_some() {
        "请求详情"
    } else {
        "运行动态详情"
    };
    open_log_dialog(title, detail, response, request_template, None, window, cx);
}

fn open_log_dialog(
    title: &'static str,
    detail: SharedString,
    response: Option<SharedString>,
    request_template: Option<SharedString>,
    archived: Option<(crate::log_archive::Archive, i64)>,
    window: &mut Window,
    cx: &mut App,
) {
    // 归档正文异步读取，先预留显示宽度。完整正文用于复制，弹窗只渲染限制长度后的预览。
    let wide = response.is_some() || request_template.is_some() || archived.is_some();
    let content = Rc::new(RefCell::new((
        response.map(|json| {
            let preview = SharedString::from(data::response_preview(&json));
            (json, preview)
        }),
        archived
            .as_ref()
            .map(|_| SharedString::from("正在读取已保存的响应…")),
        request_template,
    )));
    if let Some((archive, seq)) = archived {
        // 只更新发起查询的弹窗，关闭后即使查询返回也不会重新弹出。
        let target = Rc::downgrade(&content);
        let task = cx
            .background_executor()
            .spawn(async move { (archive.response(seq), archive.request_template(seq)) });
        window.spawn(cx, async move |cx| {
            let result = task.await;
            let Some(target) = target.upgrade() else { return };
            let mut state = target.borrow_mut();
            let (response_result, template_result) = result;
            if let Ok(Some(template)) = template_result { state.2 = Some(template.into()); }
            (state.0, state.1) = match response_result {
                Ok(Some(json)) => { let preview = data::response_preview(&json); (Some((json.into(), preview.into())), None) },
                Ok(None) => (None, Some("此请求暂无已保存的正文。请确认已开启「保存响应正文」，并在收到有效 JSON 后重新打开详情。".into())),
                Err(e) => (None, Some(format!("读取响应正文失败，请重新打开详情。{e:#}").into())),
            };
            drop(state);
            let _ = cx.update(|window, _| window.refresh());
        }).detach();
    }
    let feedback = Rc::new(std::cell::Cell::new(""));
    let scroll = ScrollHandle::new();
    let content_focus = detail_content_focus();
    window.open_dialog(cx, move |dialog, window, cx| {
        let focus = content_focus(window, cx);
        let (body, status, request_template) = content.borrow().clone();
        let (response, preview) = body.unzip();
        #[cfg(test)]
        {
            if LOG_TEST_ACTUAL_VIEWPORT.get() {
                LOG_TEST_RESPONSE.set(response.as_ref().map(|json| json.to_string()));
            }
            LOG_TEST_DETAIL.set(detail.to_string());
        }
        let p = Palette::new(cx);
        let copy_button = |id: &'static str, label: &'static str, success: &'static str, content: SharedString| {
            let feedback = feedback.clone();
            Button::new(id).small().icon(IconName::Copy).label(label).accessibility_label(label)
                .on_click(move |_, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(content.to_string()));
                    let copied = cx.read_from_clipboard().and_then(|item| item.text());
                    feedback.set(if copied.as_deref() == Some(content.as_ref()) { success } else { "复制未确认，请重试" });
                    window.refresh();
                })
        };
        // 隐藏窗口测试同步派发下一次点击，避免尚未退出的遮罩拦截列表事件。
        #[cfg(test)]
        let dialog = dialog.entrance(gpui_kit::component::dialog::DialogEntrance::None);
        let actions = row().mt_2().flex_wrap().justify_end()
            .child(div().flex_1().text_xs().text_color(p.muted).child(if feedback.get().is_empty() { "拖选文字后按 Ctrl+C 复制" } else { feedback.get() }))
            .child(copy_button("copy-log-detail", "复制详情", "已复制详情", detail.clone())
                .tooltip("复制当前日志详情"))
            .when_some(request_template.clone(), |actions, request| actions.child(
                copy_button("copy-log-request", "复制请求模板", "已复制请求模板", request).primary()
                    .tooltip("复制请求行、应用显式请求头和参数字段模板；字段和值是否隐藏由采集时设置决定，关闭隐藏可能包含可重放凭据")))
            .when_some(response.clone(), |actions, json| actions.child(
                copy_button("copy-log-response", "复制响应", "已复制响应", json)
                    .tooltip("复制完整响应 JSON；脱敏由采集时设置决定，分享前请检查凭据和个人信息")));
        #[cfg(test)]
        let actions = actions.on_children_prepainted(|cells, _, _| {
            if LOG_TEST_ACTUAL_VIEWPORT.get() { LOG_TEST_ACTIONS.set(cells); }
        });
        dialog.title(title)
            .width((cx.theme().font_size * if wide { 46. } else { 36. }).min(window.viewport_size().width * 0.9))
            .child(dialog_scroll_area(
                "log-detail-scroll", &scroll, window.viewport_size().height * 0.55,
                div().track_focus(&focus).rounded_lg().p_3().bg(p.soft).text_color(p.ink).text_sm()
                    .child(selectable_label("log-detail-body", detail.clone()))
                    .when_some(request_template.clone(), |area, request| area
                        .child(div().mt_3().pt_3().mb_2().border_t_1().border_color(p.line)
                            .font_weight(FontWeight::SEMIBOLD).child(text("网络请求模板（可能包含凭据）")))
                        .child(text("开启时请求字段和值使用占位符；关闭后会显示采集到的完整请求字段和值，模板保存在本机未加密日志中，可能包含可重放凭据。仅建议本机短时排查，分享前请检查内容。")
                            .mb_2().text_xs().text_color(p.muted))
                        .child(selectable_label("log-request-template", request).min_w_0()))
                    .when_some(status, |area, msg| area.child(text(msg).mt_3().text_color(p.muted)))
                    .when_some(preview.clone(), |area, json| area
                        .child(div().mt_3().pt_3().mb_2().border_t_1().border_color(p.line)
                            .font_weight(FontWeight::SEMIBOLD).child(text("响应正文")))
                        .child(text("是否脱敏取决于采集时的设置；更改设置不会改写此正文。")
                            .mb_2().text_xs().text_color(p.muted))
                        .child(selectable_label("log-response-json", json).min_w_0())),
            ))
            .child(actions)
    });
}

#[cfg(test)]
thread_local! {
    static LOG_TEST_ACTUAL_VIEWPORT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOG_TEST_RESPONSE: RefCell<Option<String>> = const { RefCell::new(None) };
    static LOG_TEST_DETAIL: RefCell<String> = const { RefCell::new(String::new()) };
    static LOG_TEST_ACTIONS: std::cell::Cell<Vec<Bounds<Pixels>>> = const { std::cell::Cell::new(Vec::new()) };
}

#[path = "ui_record_detail.rs"]
mod record_detail;
use record_detail::show_record;

impl Page {
    fn log_center_entry(self) -> Self {
        match self {
            Self::Dashboard => Self::LogArchive,
            _ => Self::LogCenter,
        }
    }

    fn help(self) -> &'static str {
        match self {
            Self::Dashboard => "工作台 · 管理监控房间，查看直播状态和运行日志。",
            Self::LogCenter | Self::LogArchive | Self::LogNetwork => {
                "日志中心 · 查看运行动态和网络请求，查询、导出或清理历史日志。"
            }
            Self::Pending => "待参与 · 尚未开奖的未参与和已跳过活动。打开列表不会提交参与。",
            Self::Active => "正在参与 · 查看已参与或提交后仍待确认的活动。",
            Self::Ended => "已结束 · 查看开奖结果和补查状态。结果未知时请核对官方记录。",
            Self::History => "全部记录 · 查看本机保留的各账号抽奖记录。",
            Self::Medals => {
                "勋章墙 · 查看每日任务。可选进入时点赞已保存的直播主播，弹幕需手动启动。"
            }
            Self::Account => "账号与数据 · 更新账号、导入或导出配置、编辑 JSON。",
            Self::Settings => "偏好设置 · 调整参与条件、监控频率、通知、日志和界面。",
            Self::Tools => "运行工具 · 资源与诊断、计划与提醒、数据分析和配置方案。",
        }
    }
}

impl LotteryApp {
    fn content_width(&self, window: &Window) -> f32 {
        ui_layout::content_width(
            f32::from(window.viewport_size().width),
            ui_layout::font_scale(self.config.ui_font_size),
            self.ui_preferences.sidebar_collapsed,
        )
    }

    fn title_bar(&self, p: Palette) -> TitleBar {
        TitleBar::new()
            .h(px(36.))
            .bg(p.panel)
            .border_color(p.line)
            .text_color(p.muted)
            .child(
                row()
                    .h_full()
                    .gap_2()
                    .child(div().text_color(p.accent).child(icon(IconName::Radio)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(if self.preview {
                                "B站直播抽奖助手 · 示例预览"
                            } else {
                                "B站直播抽奖助手"
                            }),
                    ),
            )
    }
    pub(super) fn activate_notice(
        &mut self,
        target: crate::notification::Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::notification::Target;
        if self.exiting || self.preview {
            return;
        }
        // 直播间由统一入口按当前播放器设置打开；成功时保持原有窗口显隐状态。
        if let Target::Room(room) = target {
            if self.open_room(room, cx) {
                return;
            }
        }
        if let Some(native) = self.native {
            native.restore(window);
        }
        self.sync_visibility(window, cx);
        match target {
            Target::Room(_) => self.navigate(Page::Dashboard, window, cx),
            Target::Account => {
                self.select_account_tab(AccountTab::Login, window, cx);
                self.navigate(Page::Account, window, cx);
            }
            Target::Settings => {
                self.reset_setting_search(window, cx);
                self.setting_group = "系统通知";
                self.settings_scroll.set_offset(point(px(0.), px(0.)));
                self.navigate(Page::Settings, window, cx);
            }
            Target::Medals => self.navigate(Page::Medals, window, cx),
            Target::Log(id) => self.locate_notice_log(id, window, cx),
            Target::Record(key) => {
                // 通知可能比内存中的活动记录保留得更久。按点击时的状态选页，快照里找不到就引导到全部记录。
                let now = crate::model::now();
                let (row, destination, filter) = {
                    let state = self.shared.lock().unwrap();
                    resolve_record_notice(key, &state.records, now, self.pending_filter)
                };
                if filter != self.pending_filter {
                    self.pending_filter = filter;
                    self.record_scroll.top();
                }
                let page = match destination {
                    RecordPage::Pending(_) => Page::Pending,
                    RecordPage::Active => Page::Active,
                    RecordPage::Ended => Page::Ended,
                    _ => Page::History,
                };
                self.navigate(page, window, cx);
                if let Some(row) = row {
                    show_record(
                        Rc::new(crate::lottery_display::record_row(&row, now)),
                        &self.shared,
                        window,
                        cx,
                    );
                } else {
                    self.report(Err(anyhow::anyhow!(RECORD_MISSING_MESSAGE)), "", cx);
                }
            }
        }
    }

    /// 勋章墙只传身份；优先读本地观测，仅缺房间号时后台查询，不修改监控配置。
    pub(super) fn open_medal_room_detail(
        &mut self,
        uid: u64,
        anchor: u64,
        room: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if room == 0
            && self
                .pending_medal_room_lookup
                .is_some_and(|(owner, host, _)| owner == uid && host == anchor)
        {
            return;
        }
        self.pending_medal_room_lookup = None;
        let result = (|| -> anyhow::Result<Option<crate::model::RoomSnapshot>> {
            anyhow::ensure!(!self.preview && !self.exiting, "当前不能打开勋章直播间详情");
            anyhow::ensure!(uid > 0 && anchor > 0, "勋章主播信息无效，请刷新勋章墙");
            let api = self.account_client.api()?;
            anyhow::ensure!(
                !api.expired() && api.local_medal_uid() == Some(uid),
                "当前登录账号与勋章墙不一致或已过期，请刷新勋章墙后重试"
            );
            let medal = self
                .medal_panel
                .read(cx)
                .room_detail_medal(uid, anchor, room)
                .ok_or_else(|| anyhow::anyhow!("勋章主播或房间已变化，请刷新勋章墙后重试"))?;
            let recent = api.recent_room(anchor, medal.link_room());
            let (source, canonical) = resolve_medal_room(
                &medal,
                recent,
                &self.config.rooms,
                &self.shared.lock().unwrap_or_else(|e| e.into_inner()).rooms,
            )?;
            if canonical == 0 {
                return Ok(None);
            }
            let seed = crate::model::RoomSnapshot {
                source,
                id: canonical,
                anchor,
                name: medal.name.clone(),
                title: medal.room_title.clone(),
                live: medal.live,
                ..Default::default()
            };
            Ok(Some(seed))
        })();
        match result {
            Ok(Some(snapshot)) => {
                // Preserve a resolved room beyond the recent-read TTL so the detail's add
                // action still works even when this medal originally had no room number.
                let medal_room = self
                    .medal_panel
                    .update(cx, |panel, _| {
                        panel.cache_detail_room(uid, anchor, snapshot.id)
                    })
                    .unwrap_or(room);
                let connection = room_filter::RoomFilter::default()
                    .rows(std::slice::from_ref(&snapshot), self.runner.is_some(), "")
                    .first()
                    .map_or(Connection::Pending, |row| row.connection);
                self.show_room_detail(
                    snapshot,
                    connection,
                    Some((uid, anchor, medal_room)),
                    self.begin_data_read(cx, self.ui_suspended),
                    window,
                    cx,
                );
            }
            Ok(None) => {
                let api = match self.account_client.api() {
                    Ok(api) if !api.expired() && api.local_medal_uid() == Some(uid) => api,
                    Ok(_) => {
                        self.report(
                            Err(anyhow::anyhow!(
                                "当前登录账号与勋章墙不一致或已过期，请刷新勋章墙后重试"
                            )),
                            "",
                            cx,
                        );
                        return;
                    }
                    Err(error) => {
                        self.report(Err(error), "", cx);
                        return;
                    }
                };
                self.medal_detail_generation = self.medal_detail_generation.wrapping_add(1);
                let token = (uid, anchor, self.medal_detail_generation);
                self.pending_medal_room_lookup = Some(token);
                let task = cx.background_executor().spawn(async move {
                    (|| -> anyhow::Result<u64> {
                        let api = api.for_medals(Default::default())?;
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()?;
                        let result = runtime.block_on(crate::medal::lookup_link_room(&api, anchor));
                        runtime.shutdown_timeout(std::time::Duration::from_secs(1));
                        result
                    })()
                });
                cx.spawn_in(window, async move |weak, cx| {
                    let result = task.await;
                    let _ = cx.update(|window, cx| {
                        weak.update(cx, |ui, cx| {
                            if ui.pending_medal_room_lookup != Some(token) {
                                return;
                            }
                            ui.pending_medal_room_lookup = None;
                            let valid = !ui.exiting
                                && !ui.preview
                                && !ui.ui_suspended
                                && ui.page == Page::Medals
                                && !window.has_active_dialog(cx)
                                && ui.account_client.current().is_some_and(|api| {
                                    !api.expired() && api.local_medal_uid() == Some(uid)
                                })
                                && ui
                                    .medal_panel
                                    .read(cx)
                                    .room_detail_medal(uid, anchor, 0)
                                    .is_some();
                            if !valid {
                                return;
                            }
                            match result {
                                Ok(room) if room > 0 => {
                                    let room = ui.medal_panel.update(cx, |panel, _| {
                                        panel.cache_detail_room(uid, anchor, room)
                                    });
                                    if let Some(room) = room {
                                        ui.open_medal_room_detail(uid, anchor, room, window, cx);
                                    }
                                }
                                Ok(_) => ui.report(
                                    Err(anyhow::anyhow!(
                                        "查询未返回有效房间号，请刷新勋章墙后重试"
                                    )),
                                    "",
                                    cx,
                                ),
                                Err(error) => ui.report(Err(error), "", cx),
                            }
                        })
                    });
                })
                .detach();
                cx.notify();
            }
            Err(error) => self.report(Err(error), "", cx),
        }
    }

    /// 切页释放离开页的展示资源并刷新目标页；不销毁设置输入实体或停止后台业务。
    pub(super) fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_with_history(page, None, window, cx);
    }

    // 定向历史入口在恢复目标页状态之后、首次刷新之前替换筛选，避免旧条件覆盖或先发一次旧查询。
    pub(super) fn navigate_with_history(
        &mut self,
        page: Page,
        history: Option<crate::database::Query>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.restore_busy && page == Page::Medals {
            return;
        }
        // 重复点击当前勋章页仍可刷新显示，但不重复触发进页任务。
        let entering_medals = self.page != page && page == Page::Medals;
        let entering_account = self.page != page && page == Page::Account;
        if self.page != page {
            if self.in_standby() {
                // 点击通知跳出极简页后，再次进入工具时不要意外回到极简模式。
                self.tools_tab = 0;
            }
            self.pending_medal_detail = None;
            self.pending_medal_room_lookup = None;
            if self.page == Page::Account {
                self.sign_in = None;
            }
            // 全屏只属于当前工作台，跨页后再返回应能直接使用侧栏和监控按钮。
            self.expanded_panel = None;
            gpui_kit::base::TextSelection::clear(window, cx);
            if self.paged() {
                self.remember_record_position();
                self.record_scroll.suspend();
                self.saved_history[usize::from(self.page == Page::Ended)] = (
                    std::mem::take(&mut self.history_query),
                    self.history_search.read(cx).value().to_string(),
                    std::mem::take(&mut self.record_scroll),
                );
            } else {
                self.record_scroll = Default::default();
            }
            self.clear_history();
            self.record_snapshot = None;
            if !self.preview && matches!(page, Page::History | Page::Ended) {
                let (query, draft, scroll) =
                    std::mem::take(&mut self.saved_history[usize::from(page == Page::Ended)]);
                self.history_query = query;
                self.history_search
                    .update(cx, |s, cx| s.set_value(draft, window, cx));
                self.record_scroll = scroll;
                self.last_record_page = None;
            }
            if self.page.shows_live_logs() {
                self.release_live_view();
            } else if self.page == Page::LogArchive {
                self.log_center.release_page();
            }
        }
        if let Some(query) = history {
            self.clear_history();
            self.history_tools_open[usize::from(page == Page::Ended)] = true;
            self.history_query = query;
            let search = self.history_query.search.clone();
            self.history_search
                .update(cx, |input, cx| input.set_value(search, window, cx));
            self.record_scroll = Default::default();
            self.last_record_page = None;
        }
        self.page = page;
        if entering_account {
            feature_host::reload_restores(self, cx);
        }
        if page == Page::LogArchive {
            self.search_logs(cx);
        }
        self.last_rooms_revision = None;
        if entering_medals {
            self.wall_rooms_revision = None;
            self.sync_wall_rooms(cx);
            self.medal_panel.update(cx, |panel, cx| panel.set_activity(self.activity.clone(), cx));
        }
        self.medal_panel.update(cx, |panel, cx| {
            if entering_medals {
                panel.on_enter(cx);
            }
            panel.tick(window, cx, page == Page::Medals && !self.ui_suspended);
        });
        self.refresh(window, cx);
        cx.notify();
    }
    /// 收起时保留图标、计数、无障碍名称和提示；侧栏折叠偏好单独持久化。
    fn sidebar(&self, p: Palette, short: bool, room_count: usize, cx: &mut Context<Self>) -> Div {
        let collapsed = self.ui_preferences.sidebar_collapsed;
        let scale = ui_layout::font_scale(self.config.ui_font_size);
        let inset = px(if collapsed { 8. } else { 12. } * scale);
        let gutter = inset.max(crate::ui_scroll::TRACK_WIDTH);
        let pages = [
            (Page::Dashboard, IconName::LayoutDashboard, "工作台"),
            (Page::Pending, IconName::Hourglass, "待参与"),
            (Page::Active, IconName::Radio, "正在参与"),
            (Page::Ended, IconName::CircleCheck, "已结束"),
            (Page::History, IconName::List, "全部记录"),
            (Page::Medals, IconName::Gift, "勋章墙"),
            (Page::LogCenter, IconName::Activity, "日志中心"),
            (Page::Account, IconName::UserRound, "账号与数据"),
            (Page::Tools, IconName::Activity, "运行工具"),
            (Page::Settings, IconName::Settings2, "偏好设置"),
        ];
        let nav = pages.into_iter().map(|(page, name, label)| {
            let selected = self.page == page
                || (page == Page::LogCenter
                    && matches!(self.page, Page::LogArchive | Page::LogNetwork));
            // 从侧栏进入日志中心时打开运行动态，工作台的历史入口直达归档。
            let pending_edit = (page == Page::Settings && self.dirty)
                || (page == Page::Account
                    && [AccountTab::Json, AccountTab::WebDav, AccountTab::Sync]
                        .into_iter()
                        .any(|tab| self.account_tab_changed(tab, cx)));
            let count = match page {
                Page::Dashboard => Some(room_count),
                Page::Pending => Some(self.panels.pending_count),
                Page::Active => Some(self.panels.active_count),
                Page::Ended => Some(self.panels.ended_count),
                Page::History => Some(self.panels.history_count),
                _ => None,
            };
            Button::new(("nav", page as usize))
                .ghost()
                .accessibility_label(if pending_edit {
                    format!("{label}，有未保存的修改")
                } else {
                    label.to_owned()
                })
                .toggled(selected)
                .w_full()
                .px(if collapsed { px(0.) } else { px(12. * scale) })
                .h(px(if short {
                    32.
                } else if collapsed {
                    38.
                } else {
                    42.
                } * scale))
                .rounded_lg()
                .bg(if selected { p.tint } else { p.panel })
                .text_color(if selected { p.accent } else { p.muted })
                .tooltip(page.help())
                .tooltip_placement(gpui_kit::component::Placement::Right)
                .when(collapsed, |button| {
                    button.tooltip_show_delay(Duration::from_millis(250))
                })
                .on_click(cx.listener(move |ui, _, window, cx| ui.navigate(page, window, cx)))
                .child(
                    row()
                        .relative()
                        .w_full()
                        .h_full()
                        .when(collapsed, |row| row.justify_center())
                        .when(selected, |r| {
                            r.child(
                                div()
                                    .absolute()
                                    .left(if collapsed { rems(0.125) } else { rems(-0.625) })
                                    .top_2()
                                    .bottom_2()
                                    .w(rems(0.1875))
                                    .rounded_full()
                                    .bg(p.accent),
                            )
                        })
                        .child(Icon::new(name).size_5())
                        .when(pending_edit, |r| {
                            r.child(
                                div()
                                    .absolute()
                                    .right_0()
                                    .top_1()
                                    .size_2()
                                    .rounded_full()
                                    .bg(p.amber),
                            )
                        })
                        .when(!collapsed, |row| {
                            row.gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_base()
                                        .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                                        .child(label),
                                )
                                .children(count.map(|n| {
                                    div()
                                        .text_xs()
                                        .px_1()
                                        .min_w(rems(1.5))
                                        .text_center()
                                        .font_weight(FontWeight::MEDIUM)
                                        .rounded_full()
                                        .when(selected, |d| {
                                            d.bg(p.accent).text_color(cx.theme().primary_foreground)
                                        })
                                        .when(!selected, |d| d.bg(p.soft).text_color(p.muted))
                                        .child(n.to_string())
                                }))
                        })
                        .when(collapsed, |row| {
                            row.children(count.map(|n| {
                                div()
                                    .absolute()
                                    .top(px(2. * scale))
                                    .right(px(2. * scale))
                                    .min_w(px(16. * scale))
                                    .px_1()
                                    .rounded_full()
                                    .bg(if selected { p.panel } else { p.soft })
                                    .text_color(if selected { p.accent } else { p.muted })
                                    .text_center()
                                    .text_size(px(9. * scale))
                                    .child(if n > 99 { "99+".into() } else { n.to_string() })
                            }))
                        }),
                )
        });
        col()
            .w(px(ui_layout::sidebar_width(collapsed) * scale))
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .flex_shrink_0()
            .gap_0()
            .py(if short {
                px(4. * scale)
            } else if collapsed {
                px(8. * scale)
            } else {
                px(12. * scale)
            })
            .px(inset)
            .bg(p.panel)
            .border_r_1()
            .border_color(p.line)
            .when(!short, |sidebar| {
                sidebar.child(
                    row()
                        .py(if collapsed {
                            px(4. * scale)
                        } else {
                            px(12. * scale)
                        })
                        .mb(if collapsed {
                            px(8. * scale)
                        } else {
                            px(12. * scale)
                        })
                        .gap_3()
                        .when(collapsed, |row| row.justify_center())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size_9()
                                .rounded_xl()
                                .bg(p.accent)
                                .text_color(cx.theme().primary_foreground)
                                .child(Icon::new(IconName::Gift).size_5()),
                        )
                        .when(!collapsed, |row| {
                            row.child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .child(text("直播抽奖助手")),
                            )
                        }),
                )
            })
            .child(
                scroll_area(
                    "sidebar-navigation",
                    &self.sidebar_scroll,
                    col().gap_1().children(nav.enumerate().map(|(i, button)| {
                        col()
                            .gap_0()
                            .flex_shrink_0()
                            .when(!short && !collapsed && matches!(i, 0 | 5 | 7), |d| {
                                let group = match i {
                                    0 => "监控与记录",
                                    5 => "工具",
                                    _ => "管理",
                                };
                                d.child(
                                    div()
                                        .px_3()
                                        .py_1()
                                        .text_xs()
                                        .text_color(p.muted)
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(group),
                                )
                            })
                            .when(!short && collapsed && (i == 5 || i == 7), |d| {
                                d.mt_2().pt_2().border_t_1().border_color(p.line)
                            })
                            .child(button)
                    })),
                )
                // 视口延伸至侧栏分隔线，轨道使用原有右侧留白，不挤占计数和角标。
                .w_auto()
                .mr(-inset)
                .pr(gutter)
                .child(crate::ui_scroll::viewport_corners(Some(p.panel)).right(gutter)),
            )
            .child(
                row()
                    .id("free-activities")
                    .justify_center()
                    .gap_2()
                    .text_xs()
                    .py_1()
                    .when(!short, |r| r.mb_2())
                    .rounded_lg()
                    .bg(p.wash(p.green))
                    .text_color(p.green)
                    .child(icon(IconName::ShieldCheck))
                    .when(!collapsed, |r| r.child(text("仅参与免费活动")))
                    .tooltip(|window, cx| {
                        Tooltip::new("仅参与免费活动。自动参与天选和红包需在偏好设置中分别开启。")
                            .build(window, cx)
                    }),
            )
            .child(
                Button::new("about-version")
                    .ghost()
                    .w_full()
                    .flex_shrink_0()
                    .when(collapsed || short, |button| button.h(px(28. * scale)))
                    .icon(IconName::Info)
                    .accessibility_label(format!(
                        "当前版本 v{}，查看更新日志",
                        crate::app_info::VERSION
                    ))
                    .tooltip(format!(
                        "当前版本 v{} · 版本与更新日志",
                        crate::app_info::VERSION
                    ))
                    .tooltip_placement(gpui_kit::component::Placement::Right)
                    .when(!collapsed, |button| {
                        button.label(format!("v{} · 更新日志", crate::app_info::VERSION))
                    })
                    .on_click(|_, window, cx| about::show_about(window, cx)),
            )
            .child(
                Button::new("hide-tray")
                    .ghost()
                    .w_full()
                    .when(collapsed || short, |button| button.h(px(28. * scale)))
                    .icon(IconName::ArrowDownToLine)
                    .accessibility_label("隐藏到托盘")
                    .tooltip("隐藏到托盘后，监控和勋章任务继续运行。可从托盘恢复窗口。")
                    .tooltip_placement(gpui_kit::component::Placement::Right)
                    .when(!collapsed, |button| button.label("隐藏到托盘"))
                    .disabled(self.tray.is_none() || self.exiting)
                    .on_click(cx.listener(|ui, _, window, cx| ui.hide(window, cx))),
            )
            .child(
                Button::new("quit")
                    .ghost()
                    .w_full()
                    .when(collapsed || short, |button| button.h(px(28. * scale)))
                    .icon(IconName::LogOut)
                    .accessibility_label("退出程序")
                    .tooltip("停止监控和勋章任务，等待后台请求结束后退出程序。")
                    .tooltip_placement(gpui_kit::component::Placement::Right)
                    .when(!collapsed, |button| {
                        button.label(if self.exiting {
                            "正在退出…"
                        } else {
                            "退出程序"
                        })
                    })
                    .disabled(self.exiting)
                    .on_click(cx.listener(|ui, _, window, cx| ui.confirm_exit(window, cx))),
            )
    }
    fn header(&self, p: Palette, narrow: bool, cx: &mut Context<Self>) -> Div {
        let running = self.runner.is_some();
        let status_color = if self.exiting
            || self.stopping
            || self.restore.pending()
            || self.resume_at.is_some()
        {
            p.amber
        } else if running {
            p.green
        } else {
            p.muted
        };
        let sidebar_action = if self.ui_preferences.sidebar_collapsed {
            "展开侧边栏"
        } else {
            "收起侧边栏"
        };
        row()
            .w_full()
            .gap(if narrow { rems(0.25) } else { rems(0.75) })
            .child(
                Button::new("toggle-sidebar")
                    .ghost()
                    .icon(if self.ui_preferences.sidebar_collapsed {
                        IconName::PanelLeftOpen
                    } else {
                        IconName::PanelLeftClose
                    })
                    .accessibility_label(sidebar_action)
                    .tooltip(format!("{sidebar_action}  Ctrl+B"))
                    .aria_expanded(!self.ui_preferences.sidebar_collapsed)
                    .on_click(cx.listener(|ui, _, _, cx| ui.toggle_sidebar(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(narrow, |title| title.text_lg())
                    .when(!narrow, |title| title.text_xl())
                    .font_weight(FontWeight::BOLD)
                    .child(text(self.page.title())),
            )
            .child(
                Button::new("search-everywhere")
                    .ghost()
                    .icon(IconName::Search)
                    .accessibility_label("全局搜索")
                    .tooltip("搜索页面、设置、房间和历史记录  Ctrl+K")
                    .disabled(self.exiting)
                    .on_click(cx.listener(|ui, _, window, cx| ui.focus_search(window, cx))),
            )
            .child(self.inbox_button(p, cx))
            .when(self.page == Page::Dashboard, |header| {
                header.child(
                    Button::new("quick-medal-like")
                        .small()
                        .accessibility_label("快捷点赞")
                        .icon(IconName::ThumbsUp)
                        .when(!narrow, |b| b.label("快捷点赞"))
                        .tooltip(
                            "打开勋章墙，用本账号已保存的名单点赞正在直播的主播。临时勾选不参与。",
                        )
                        .disabled(
                            self.preview
                                || self.exiting
                                || self.stopping
                                || self.medal_panel.read(cx).busy(),
                        )
                        .on_click(cx.listener(|ui, _, window, cx| {
                            if ui.exiting
                                || ui.stopping
                                || ui.preview
                                || ui.medal_panel.read(cx).busy()
                            {
                                return;
                            }
                            ui.medal_panel.update(cx, |panel, cx| panel.quick_like(cx));
                            ui.navigate(Page::Medals, window, cx);
                        })),
                )
            })
            .child(
                Button::new("theme")
                    .ghost()
                    .icon(if cx.theme().mode == ThemeMode::Dark {
                        IconName::Sun
                    } else {
                        IconName::Moon
                    })
                    .accessibility_label("切换浅色或深色主题")
                    .tooltip(if self.json_dirty {
                        "请先应用或重置 JSON，再切换主题。"
                    } else {
                        "立即切换并保存浅色或深色主题。可在「界面」中恢复跟随系统。"
                    })
                    .disabled(self.exiting || self.stopping || self.json_dirty)
                    .on_click(cx.listener(|ui, _, window, cx| ui.toggle_theme(window, cx))),
            )
            .child(
                row()
                    .gap_1()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(status_color)
                    .when(!narrow, |r| {
                        r.px_2().py_1().rounded_full().bg(p.wash(status_color))
                    })
                    .font_weight(FontWeight::MEDIUM)
                    .whitespace_nowrap()
                    .child(div().size_2().rounded_full().bg(status_color))
                    .child(text(if self.exiting {
                        "正在退出"
                    } else if self.restore.pending() {
                        "正在恢复记录"
                    } else if self.stopping {
                        "正在暂停"
                    } else if self.resume_at.is_some() {
                        "定时暂停中"
                    } else if running {
                        "监控运行中"
                    } else {
                        "监控已暂停"
                    })),
            )
            .child(
                Button::new("run-control")
                    .primary()
                    .icon(if running {
                        IconName::Pause
                    } else {
                        IconName::Play
                    })
                    .label(if running {
                        "暂停监控"
                    } else {
                        "开始监控"
                    })
                    .tooltip(if self.preview {
                        "示例预览不连接账号，无法启动监控。"
                    } else if running {
                        "仅暂停房间监控，勋章任务继续。可在托盘选择定时暂停。"
                    } else if self.dirty || self.json_dirty {
                        "请先处理未保存的设置和 JSON 修改，再启动监控。"
                    } else if self.config.rooms.is_empty() {
                        "请先在工作台添加直播间。"
                    } else {
                        "验证账号并监控所有已添加房间。是否自动参与取决于已保存的设置。"
                    })
                    .disabled(
                        self.preview
                            || self.restore.pending()
                            || self.stopping
                            || self.exiting
                            || self.restore_busy
                            || (!running
                                && (self.dirty || self.json_dirty || self.config.rooms.is_empty())),
                    )
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        if running {
                            ui.stop(cx);
                        } else {
                            ui.start(cx);
                        }
                    })),
            )
    }
    fn open_metric(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if page == Page::Dashboard {
            self.toggle_panel(DashboardPanel::Rooms, window, cx);
        } else {
            self.navigate(page, window, cx);
        }
    }

    fn stats(&self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let narrow = self.content_width(window) < 770.;
        let dense =
            self.config.compact_layout || window.viewport_size().height < window.rem_size() * 46.;
        let metrics = [
            (
                "监控房间",
                self.config.rooms.len(),
                "全屏管理直播间",
                IconName::Tv,
                Page::Dashboard,
            ),
            (
                "待参与",
                self.panels.pending_count,
                "未参与及已跳过",
                IconName::Hourglass,
                Page::Pending,
            ),
            (
                "正在参与",
                self.panels.active_count,
                "等待开奖的活动",
                IconName::Radio,
                Page::Active,
            ),
            (
                "已结束",
                self.panels.ended_count,
                "查看结果与补查状态",
                IconName::CircleCheck,
                Page::Ended,
            ),
            (
                "全部记录",
                self.panels.history_count,
                "跨账号保留的活动",
                IconName::List,
                Page::History,
            ),
        ];
        row().gap_3().when(narrow, |row| row.gap_2()).children(
            self.ui_preferences
                .dashboard
                .safe_order()
                .into_iter()
                .filter(|&i| self.ui_preferences.dashboard.visible[i])
                .map(|i| (i, metrics[i]))
                .map(|(index, (title, count, hint, name, page))| {
                    let tone = match page {
                        Page::Pending => p.amber,
                        Page::Active => p.green,
                        Page::Ended => p.blue,
                        Page::History => p.muted,
                        _ => p.accent,
                    };
                    let help = if page == Page::Dashboard {
                        "全屏管理直播间，按 Esc 返回工作台。"
                    } else {
                        page.help()
                    };
                    card(p)
                        .id(("metric", index))
                        .role(Role::Button)
                        .focusable()
                        .tab_stop(true)
                        .aria_label(format!("{title} {count}，{help}"))
                        .tooltip(move |window, cx| Tooltip::new(help).build(window, cx))
                        .flex_1()
                        .min_w_0()
                        .p(rems(if narrow || dense { 0.5 } else { 0.875 }))
                        .gap_1()
                        .when(!dense && !narrow, |d| {
                            d.border_t_2().border_color(tone.opacity(0.35))
                        })
                        .when(dense, |d| d.gap_0().py_1())
                        .cursor_pointer()
                        .hover(move |style| style.border_color(tone).bg(p.wash(tone)))
                        .focus_visible(move |style| style.border_color(p.accent).bg(p.tint))
                        .on_key_down(cx.listener(move |ui, event: &KeyDownEvent, window, cx| {
                            if crate::ui::detail_key(event, window, cx) {
                                ui.open_metric(page, window, cx);
                            }
                        }))
                        .on_click(cx.listener(move |ui, event, window, cx| {
                            if crate::ui::detail_click(event, window, cx) {
                                ui.open_metric(page, window, cx);
                            }
                        }))
                        .child(
                            row()
                                .justify_between()
                                .text_color(p.muted)
                                .text_sm()
                                .gap_1()
                                .child(text(title).truncate().font_weight(FontWeight::MEDIUM))
                                .when(!narrow, |r| {
                                    r.child(
                                        div().flex_shrink_0().text_color(tone).child(icon(name)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_color(tone)
                                .when(dense || narrow, |d| d.text_xl())
                                .when(!dense && !narrow, |d| d.text_2xl())
                                .font_weight(FontWeight::BOLD)
                                .child(text(count.to_string())),
                        )
                        .when(!narrow && !dense, |container| {
                            container.child(
                                div()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child(text(hint).truncate()),
                            )
                        })
                }),
        )
    }
    fn room_status_menu<T: Copy + Eq + 'static>(
        title: &'static str,
        help: &'static str,
        selected: Option<T>,
        choices: [T; 4],
        label: fn(T) -> &'static str,
        set: fn(&mut RoomFilter, Option<T>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let app = cx.weak_entity();
        Button::new(title)
            .small()
            .label(selected.map_or(title, label))
            .tooltip(help)
            .accessibility_label(format!(
                "按{title}筛选，当前{}",
                selected.map_or("全部", label)
            ))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for choice in std::iter::once(None).chain(choices.map(Some)) {
                    let app = app.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.map_or("全部", label))
                            .checked(choice == selected)
                            .on_click(move |_, _, cx| {
                                let _ = app.update(cx, |ui, cx| {
                                    set(&mut ui.ui_preferences.room_filter, choice);
                                    ui.room_filter_changed(cx);
                                });
                            }),
                    );
                }
                menu.accessibility_label(title)
            })
    }
    fn room_filter_bar(&self, active: bool, cx: &mut Context<Self>) -> Div {
        row()
            .flex_wrap()
            .gap_2()
            .px_4()
            .pb_3()
            .flex_shrink_0()
            .child(
                div().flex_1().min_w(rems(8.)).child(
                    Input::new(&self.room_search)
                        .small()
                        .prefix(icon(IconName::Search))
                        .aria_label("搜索房间号、主播或直播间标题")
                        .cleanable(true),
                ),
            )
            .child(self.room_group_menu(cx))
            .child(Self::room_status_menu(
                "直播状态",
                "按最近一次查询的开播状态筛选。待确认表示暂时没有直播状态。",
                self.ui_preferences.room_filter.live,
                Live::ALL,
                Live::label,
                |filter, value| filter.live = value,
                cx,
            ))
            .child(Self::room_status_menu(
                "连接状态",
                "监听中表示已连接弹幕。轮询中表示定时检查，仍在监控。",
                self.ui_preferences.room_filter.connection,
                Connection::ALL,
                Connection::label,
                |filter, value| filter.connection = value,
                cx,
            ))
            .child(
                Button::new("clear-room-filter")
                    .small()
                    .ghost()
                    .label("清空筛选")
                    .tooltip("清除搜索词、房间分组和状态筛选，保留所有监控房间。")
                    .disabled(!active)
                    .on_click(cx.listener(|ui, _, window, cx| ui.clear_room_filter(window, cx))),
            )
    }
    fn activity_toolbar(&self, columns: RoomColumns, cx: &mut Context<Self>) -> Div {
        let choices = ["默认排序", "红包优先", "即将开奖", "直播优先"];
        let selected = usize::from(self.activity_sort.min(3));
        let app = cx.weak_entity();
        div().flex_shrink_0().child(
            Button::new("room-activity-sort")
                .small()
                .label(if columns.toolbar_labels { choices[selected] } else { "排序" })
                .tooltip(format!("直播间排序：{}，始终保留置顶", choices[selected]))
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    for (mode, name) in choices.into_iter().enumerate() {
                        let app = app.clone();
                        menu = menu.item(PopupMenuItem::new(name).checked(mode == selected)
                            .on_click(move |_, _, cx| {
                                let _ = app.update(cx, |ui, cx| {
                                    ui.activity_sort = mode as u8;
                                    ui.room_rows_cache = None;
                                    ui.room_scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
                                    cx.notify();
                                });
                            }));
                    }
                    menu.accessibility_label("直播间排序")
                }),
        )
    }
    fn room_rows(
        &self,
        entries: &[room_filter::RoomRow],
        columns: RoomColumns,
        wide: bool,
        p: Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let disabled = self.stopping || self.exiting || self.json_dirty;
        entries.iter().map(|entry| {
            let snapshot = &self.rooms[entry.index];
            let room = snapshot.source;
            let name = crate::model::host_name(&snapshot.name);
            let title = if snapshot.title.is_empty() { "—" } else { &snapshot.title };
            let title = self.room_group_title(room, title);
            let live_time = if entry.live == Live::Streaming { snapshot.live_time.as_deref().unwrap_or("—") } else { "—" };
            let detail_snapshot = snapshot.clone();
            let detail_connection = entry.connection;
            let linked_anchor = snapshot.anchor;
            let linked_room = if snapshot.id == 0 { room } else { snapshot.id };
            let linked_medal = self.linked_medal(linked_anchor, linked_room, cx);
            let now = crate::model::now();
            let activity = self.activity.get(linked_room);
            let activity_label = activity.map(|a| a.label(now)).filter(|s| !s.is_empty());
            let mut tooltip = format!("打开{name}的直播间详情 · Enter / 空格，拖选可复制");
            if let Some(item) = activity {
                tooltip.push('\n');
                tooltip.push_str(&item.summary(now));
            }
            let ops = row()
                .w(rems(columns.ops))
                .flex_shrink_0()
                .gap_0()
                .when(!self.room_batch_mode, |ops| ops.child(self.room_group_button(room, p, cx)))
                .when(!self.room_batch_mode, |ops| {
                    let notice = self.config.live_notice_rooms.contains(&room);
                    ops.child(
                        Button::new(("live-notice", room)).ghost().small().icon(IconName::Bell)
                            .accessibility_label(format!("{name} 开播提醒"))
                            .when(notice, |button| button.bg(p.tint).text_color(p.accent))
                            .toggled(notice)
                            .tooltip(if notice { "关闭开播提醒" } else { "开启开播提醒" })
                            .disabled(disabled)
                            .on_click(cx.listener(move |ui, _, window, cx| ui.toggle_live_notice(room, window, cx))),
                    )
                })
                .when(!self.room_batch_mode, |ops| ops.child(
                    Button::new(("open-room", room))
                        .ghost()
                        .small()
                        .icon(IconName::ExternalLink)
                        .accessibility_label(format!("打开 {name} 的直播间"))
                        .tooltip("打开直播间")
                        .disabled(self.preview)
                        .on_click(cx.listener(move |ui, _, _, cx| { ui.open_room(room, cx); })),
                ))
                .when(!self.room_batch_mode, |ops| ops.child(
                    Button::new(("remove-room", room))
                        .ghost()
                        .small()
                        .when(!disabled, |b| b.text_color(p.danger))
                        .icon(IconName::Trash)
                        .accessibility_label(format!("移除 {name} 的直播间"))
                        .tooltip("从监控列表移除这个房间并保存。已有抽奖记录会保留。")
                        .disabled(disabled)
                        .on_click(cx.listener(move |ui, _, window, cx| {
                            ui.remove_room(room, window, cx)
                        })),
                ));
            #[cfg(test)]
            let ops = ops.on_children_prepainted(move |buttons, _, _| {
                if room_detail_tests::ACTIVE.get() && room == 10001 {
                    room_detail_tests::NOTICE.set(buttons.get(1).copied());
                }
            });
            let rendered = row();
            #[cfg(test)]
            let rendered = rendered.on_children_prepainted(move |bounds, _, _| {
                if live_time_tests::ACTIVE.get() {
                    live_time_tests::ROWS.with_borrow_mut(|samples| samples.push((room, bounds.clone())));
                }
                if room_detail_tests::ACTIVE.get() {
                    room_detail_tests::INFO.with_borrow_mut(|samples| {
                        if let Some(info) = bounds.first() { samples.push((room, *info)); }
                    });
                }
            });
            // 悬停范围与整行的底色一致，键盘焦点只绑到信息区，避免截获右侧操作的按键。
            let info = row().id(("room-info", room));
            let focus = self.detail_focus.handle(&info, window, cx);
            let rendered = self.detail_focus.follow(rendered.id(("room-row", room)), focus.clone())
                .w_full()
                .min_w_0()
                .h(rems(columns.row_height))
                .gap_2()
                .flex_shrink_0()
                .px_3()
                // 加上视口预留的 0.75rem，和表头的 pr_5 对齐。
                .pr_2()
                .text_sm()
                .border_b_1()
                .border_color(p.line)
                .hover(move |style| style.bg(p.soft))
                .when(self.room_batch_mode, |row| row.child(
                    div().w(rems(1.5)).flex_shrink_0().flex().justify_center().child(
                        Checkbox::new(("room-batch-select", room))
                            .checked(self.room_batch_selection.contains(&room))
                            .accessibility_label(format!("选择 {name} 房间 {room}"))
                            .disabled(disabled)
                            .on_change(cx.listener(move |ui, checked: &bool, _, cx| {
                                ui.toggle_room_batch_selection(room, *checked, cx)
                            }))
                    )
                ))
                .child(row().flex_1().min_w_0().gap_2().child(
                    info.track_focus(&focus)
                    .flex_1().min_w_0().gap_2().h_full()
                    .role(Role::Button)
                    .aria_label(format!("打开{name}直播间详情"))
                    .cursor_pointer()
                    .focus_visible(|style| style.underline())
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .on_click(cx.listener({
                        let snapshot = detail_snapshot.clone();
                        move |ui, event, window, cx| {
                            if !detail_click(event, window, cx) { return; }
                            ui.show_room_detail(snapshot.clone(), detail_connection, None,
                                ui.begin_data_read(cx, ui.ui_suspended), window, cx);
                        }
                    }))
                    .capture_key_down(cx.listener({
                        let snapshot = detail_snapshot;
                        move |ui, event: &KeyDownEvent, window, cx| {
                        #[cfg(test)]
                        if room_detail_tests::ACTIVE.get() {
                            room_detail_tests::INFO_KEY_EVENTS.with_borrow_mut(|events| {
                                events.push((room, event.keystroke.key.clone()));
                            });
                        }
                        if detail_key(event, window, cx) {
                            ui.show_room_detail(snapshot.clone(), detail_connection, None,
                                ui.begin_data_read(cx, ui.ui_suspended), window, cx);
                        }
                    }}))
                    .child(col().gap_0().flex_1().min_w_0()
                        .child(row().gap_2().min_w_0()
                            .child(div().w(rems(if !wide && linked_medal.is_some() { columns.host - 3. } else { columns.host })).flex_shrink_0().min_w_0()
                                .child(text(name.to_owned()).truncate().min_w_0().font_weight(FontWeight::SEMIBOLD)))
                            .child(room_title_text(title.to_owned(), p)))
                        .when_some(activity_label, |info, value| info.child(
                            div().text_xs().truncate().text_color(p.accent).child(value)
                        ))))
                    .when_some(linked_medal, |info, medal| info.child(
                        Button::new(("room-linked-medal", room))
                            .ghost()
                            .small()
                            .compact()
                            .label(if wide {
                                format!("{} Lv.{}", medal.medal_name, medal.level)
                            } else {
                                format!("Lv.{}", medal.level)
                            })
                            .when(medal.lit == Some(true), |button| button.bg(p.tint).text_color(p.accent))
                            .accessibility_label(format!("{}，{}级，定位到勋章墙", medal.medal_name, medal.level))
                            .tooltip({
                                let mut tip = format!("{} Lv.{} · {} · 定位到勋章墙", medal.medal_name, medal.level, medal.light_label());
                                if medal.task_day != crate::medal::beijing_day(now) {
                                    tip.push_str("\n今日任务待查");
                                } else if medal.tasks == crate::medal::Tasks::default() {
                                    tip.push_str("\n今日暂无可用任务");
                                } else {
                                    for (kind, task) in [("点赞", &medal.tasks.like), ("观看", &medal.tasks.watch), ("弹幕", &medal.tasks.danmaku)] {
                                        if let Some(task) = task {
                                            tip.push_str(&format!("\n{kind} {}/{}{}", task.current, task.target, if task.done { " · 已完成" } else { "" }));
                                        }
                                    }
                                    if !medal.detail_verified { tip.push_str("\n上次进度，待复查"); }
                                }
                                tip
                            })
                            .on_click(cx.listener(move |ui, _, window, cx| {
                                cx.stop_propagation();
                                ui.go_to_medal(linked_anchor, linked_room, window, cx);
                            }))
                    ))
                )
                .child(div().w(rems(columns.time)).flex_shrink_0().child(room_time_text(live_time.to_owned(),p)))
                .child(div().flex().w(rems(columns.live)).flex_shrink_0().child(badge(
                    entry.live.label(),
                    if entry.live == Live::Streaming {
                        p.green
                    } else {
                        p.muted
                    },
                    p,
                )))
                .child(
                    div()
                        .w(rems(columns.connection))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(if entry.connection == Connection::Listening {
                            p.green
                        } else {
                            p.muted
                        })
                        .child(text(entry.connection.label())),
                )
                .child(ops);
            rendered
        }).collect()
    }

    fn dashboard_layout_view(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let layout = self.ui_preferences.dashboard;
        let order = layout.safe_order();
        let names = ["监控房间", "待参与", "正在参与", "已结束", "全部记录"];
        let mut body = col().child(tool_title("工作台布局"))
            .child(text("调整顶部卡片和模块。关闭运行动态后仍可通过 Ctrl+Alt+Enter 全屏查看日志。资源卡片可见时按需采样。")
                .text_sm().text_color(p.muted));
        for (pos, id) in order.into_iter().enumerate() {
            let mut line = row().gap_2().child(
                Button::new(("dashboard-tile", id))
                    .label(format!(
                        "{} · {}",
                        names[id],
                        if layout.visible[id] {
                            "显示"
                        } else {
                            "隐藏"
                        }
                    ))
                    .toggled(layout.visible[id])
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        let visible = &mut ui.ui_preferences.dashboard.visible[id];
                        *visible = !*visible;
                        ui.save_ui_preferences(cx);
                    })),
            );
            for (left, title) in [(true, "左移"), (false, "右移")] {
                let target = if left {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(order.len() - 1)
                };
                line = line.child(
                    Button::new((if left { "tile-left" } else { "tile-right" }, id))
                        .small()
                        .label(title)
                        .disabled(target == pos)
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            let layout = &mut ui.ui_preferences.dashboard;
                            layout.order = layout.safe_order();
                            layout.order.swap(pos, target);
                            ui.save_ui_preferences(cx);
                        })),
                );
            }
            body = body.child(line);
        }
        let mut options = row().gap_2().flex_wrap();
        for (index, (name, enabled)) in [
            ("房间列表", layout.rooms),
            ("奖品与统计快捷操作", layout.shortcuts),
            ("资源卡片", layout.resources),
            ("连接健康", layout.network),
            ("勋章任务", layout.medal_task),
            ("日志放在房间之前", layout.logs_first),
        ]
        .into_iter()
        .enumerate()
        {
            options = options.child(
                Button::new(("dashboard-option", index))
                    .label(format!("{name}：{}", if enabled { "开" } else { "关" }))
                    .toggled(enabled)
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        let d = &mut ui.ui_preferences.dashboard;
                        let value = match index {
                            0 => &mut d.rooms,
                            1 => &mut d.shortcuts,
                            2 => &mut d.resources,
                            3 => &mut d.network,
                            4 => &mut d.medal_task,
                            _ => &mut d.logs_first,
                        };
                        *value = !*value;
                        ui.save_ui_preferences(cx);
                    })),
            );
        }
        body.child(options).child(
            row()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("dashboard-summary")
                        .label(if layout.summary {
                            "运行概况：开"
                        } else {
                            "运行概况：关"
                        })
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.ui_preferences.dashboard.summary =
                                !ui.ui_preferences.dashboard.summary;
                            ui.save_ui_preferences(cx);
                        })),
                )
                .child(
                    Button::new("dashboard-logs")
                        .label(if layout.logs {
                            "运行动态：开"
                        } else {
                            "运行动态：关"
                        })
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.ui_preferences.dashboard.logs = !ui.ui_preferences.dashboard.logs;
                            ui.save_ui_preferences(cx);
                        })),
                )
                .child(
                    Button::new("dashboard-reset")
                        .label("恢复布局默认值")
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.ui_preferences.dashboard = Default::default();
                            ui.save_ui_preferences(cx);
                        })),
                )
                .child(
                    Button::new("dashboard-preview")
                        .primary()
                        .label("查看工作台")
                        .on_click(cx.listener(|ui, _, w, cx| ui.navigate(Page::Dashboard, w, cx))),
                ),
        )
    }

    fn tools_tabs(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let buttons = [
            "资源与诊断",
            "计划与提醒",
            "统计与维护",
            "配置方案",
            "连接健康",
            "极简挂机",
            "数据分析",
            "奖品台账",
            "通知历史",
            "全局搜索",
            "工作台布局",
            "桌面控制",
            "系统状态",
            "系统维护",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, title)| {
            p.segment(Button::new(("tools-tab", index)), self.tools_tab == index)
                .label(title)
                .on_click(cx.listener(move |ui, _, window, cx| {
                    if ui.tools_tab != index {
                        gpui_kit::base::TextSelection::clear(window, cx);
                        ui.tools_tab = index;
                        ui.tools_scroll.set_offset(Default::default());
                        cx.notify();
                    }
                }))
        });
        let bar = p.segment_bar().flex_wrap().children(buttons);
        #[cfg(test)]
        let bar = bar.on_children_prepainted(|items, _, _| render_tests::TOOLS_TABS.set(items));
        col().mx_5().mb_2().flex_shrink_0().child(bar)
    }

    fn tools_view(&mut self, p: Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if self.in_standby() {
            return self.standby_view(cx);
        }
        let content = match self.tools_tab {
            1 => col()
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("red-scope")
                                .label("红包参与范围")
                                .on_click(cx.listener(|ui, _, w, cx| ui.open_red_scope(w, cx))),
                        )
                        .child(
                            Button::new("red-alerts")
                                .label("定向红包提醒")
                                .on_click(cx.listener(|ui, _, w, cx| ui.open_red_alerts(w, cx))),
                        ),
                )
                .child(text(
                    "范围只限制自动参与，不会开启自动参与或替代官方资格校验。提醒可单独设置。",
                ))
                .child(self.automation_view(window, cx)),
            2 => self.insights_view(window, cx),
            3 => self.profiles_view(window, cx),
            4 => self.connections_view(window, cx),
            6 => self.analytics_view(window, cx),
            7 => self.prizes_view(window, cx),
            8 => self.notice_history_view(window, cx),
            9 => self.search_view(window, cx),
            10 => self.dashboard_layout_view(p, cx),
            11 => return self.desktop_view(cx),
            system::TAB => return self.system_view(cx),
            maintenance::TAB => {
                let panel = self.maintenance_view(p, cx);
                #[cfg(test)]
                let panel = panel.on_children_prepainted(|rows, _, _| {
                    render_tests::MAINTENANCE_ROWS.set(rows)
                });
                return panel;
            }
            _ => {
                return col()
                    .child(
                        card(p)
                            .p_4()
                            .gap_2()
                            .child(tool_title("刷新与缓存"))
                            .child(self.performance_controls(cx)),
                    )
                    .child(p.panel_frame(self.resources_view(window, cx)).p_4());
            }
        };
        // 直接给内容根节点加外框，保留统计、台账和通知的独立滚动视口。
        p.panel_frame(content).min_w_0().p_4()
    }

    pub(super) fn cached_dashboard_rows(&mut self) -> Rc<Vec<room_filter::RoomRow>> {
        let running = self.runner.is_some() || self.preview;
        if let Some((previous, rows)) = &self.room_rows_cache {
            if *previous == running {
                return rows.clone();
            }
        }
        let rows = self.ui_preferences.room_filter.rows(
            &self.rooms,
            running,
            &self.ui_preferences.room_search,
        );
        let mut ordered = rows;
        if matches!(self.activity_sort, 1..=3) {
            let now = crate::model::now();
            ordered.sort_by_cached_key(|entry| {
                let snapshot = &self.rooms[entry.index];
                let room = if snapshot.id == 0 { snapshot.source } else { snapshot.id };
                let activity = self.activity.get(room).filter(|item| item.next_end > now);
                match self.activity_sort {
                    1 => u64::MAX - activity.map_or(0, |item| item.red as u64),
                    2 => activity.map_or(u64::MAX, |item| item.next_end),
                    _ => u64::from(entry.live != Live::Streaming),
                }
            });
        }
        // 分组筛选后稳定置顶，同一置顶等级保留上面的活动顺序。
        let visible = Rc::new(self.grouped_room_rows(ordered));
        self.room_rows_cache = Some((running, visible.clone()));
        visible
    }

    fn dashboard_extras(&self, cx: &mut Context<Self>) -> Div {
        let d = self.ui_preferences.dashboard;
        let mut actions = row().flex_wrap().flex_shrink_0().gap_1();
        if !d.rooms {
            actions = actions.child(
                Button::new("dashboard-open-rooms")
                    .small()
                    .label("管理房间")
                    .on_click(cx.listener(|ui, _, window, cx| {
                        ui.toggle_panel(DashboardPanel::Rooms, window, cx)
                    })),
            );
        }
        if d.shortcuts {
            actions = actions
                .child(
                    Button::new("dashboard-wins")
                        .small()
                        .label("最近中奖")
                        .disabled(self.preview || self.restore.pending() || self.restore_busy)
                        .on_click(cx.listener(|ui, _, w, cx| {
                            ui.navigate_with_history(
                                Page::History,
                                Some(crate::database::Query {
                                    wins: true,
                                    ..Default::default()
                                }),
                                w,
                                cx,
                            )
                        })),
                )
                .child(
                    Button::new("dashboard-claims")
                        .small()
                        .label("天选跟进")
                        .disabled(self.preview || self.restore.pending() || self.restore_busy)
                        .on_click(cx.listener(|ui, _, w, cx| ui.show_claims(w, cx))),
                );
        }
        let mut links = vec![];
        if d.shortcuts {
            links.push((6, "数据分析".to_string()));
        }
        if d.resources {
            let label = self.resources.latest_load().map_or_else(
                || "资源采样中".into(),
                |(cpu, bytes)| format!("CPU {cpu:.1}% · {} MiB", bytes >> 20),
            );
            links.push((0, label));
        }
        if d.network {
            let state = self.shared.lock().unwrap();
            let health = &state.connections;
            let label = if state.running && health.account_generation == state.account_generation {
                format!("连接 {} · 断线 {}", health.connected, health.disconnects)
            } else {
                "连接健康 · 未运行".into()
            };
            links.push((4, label));
        }
        for (index, label) in links {
            actions = actions.child(
                Button::new(("dashboard-link", index))
                    .small()
                    .label(label)
                    .on_click(cx.listener(move |ui, _, w, cx| {
                        ui.tools_tab = index;
                        ui.tools_scroll.set_offset(Default::default());
                        ui.navigate(Page::Tools, w, cx);
                    })),
            );
        }
        if d.medal_task {
            let label = self.medal_panel.read(cx).task_progress().map_or_else(
                || "勋章任务 · 空闲".into(),
                |task| {
                    format!(
                        "勋章进度 {} / {}",
                        task.done,
                        task.total.map_or_else(|| "—".into(), |n| n.to_string())
                    )
                },
            );
            actions = actions.child(text(label).text_sm());
        }
        actions
    }

    /// 工作台中房间列表和日志分别滚动；短窗口压缩日志高度，给房间列表保留空间。
    fn dashboard(&mut self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let d = self.ui_preferences.dashboard;
        let short = window.viewport_size().height < window.rem_size() * 47.5;
        let rooms = (d.rooms || self.expanded_panel == Some(DashboardPanel::Rooms)).then(|| {
            let visible = self.cached_dashboard_rows();
            self.dashboard_rooms(visible, p, window, cx)
        });
        if self.expanded_panel == Some(DashboardPanel::Rooms) {
            return rooms.expect("expanded room panel");
        }
        let mut body = col()
            .gap_3()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .when(short, |d| d.gap_1())
            .when(d.visible.contains(&true), |d| {
                d.child(div().flex_shrink_0().child(self.stats(p, window, cx)))
            })
            .when(d.summary, |d| d.child(self.monitor_summary(short, p, cx)))
            .when(
                !d.rooms || d.shortcuts || d.network || d.medal_task || d.resources,
                |d| d.child(self.dashboard_extras(cx)),
            );
        let logs = d.logs.then(|| {
            let panel = self.log_panel(p, cx);
            if !d.rooms {
                return panel.flex_1().min_h_0();
            }
            panel.flex_shrink_0().h(px(if short {
                106.
            } else if self.config.compact_layout {
                166.
            } else {
                196.
            }))
        });
        let panels = if d.logs_first {
            [logs, rooms]
        } else {
            [rooms, logs]
        };
        for panel in panels.into_iter().flatten() {
            body = body.child(panel);
        }
        body
    }

    fn dashboard_rooms(
        &self,
        visible: Rc<Vec<room_filter::RoomRow>>,
        p: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let disabled = self.stopping || self.exiting || self.json_dirty;
        let expanded = self.expanded_panel == Some(DashboardPanel::Rooms);
        // 列宽以当前字号的 rem 折算：先扣侧栏和页面左右 px_5 留白，再决定压缩列宽还是保留顶部栏文字标签。
        let rem = f32::from(window.rem_size()).max(1.);
        let sidebar = if expanded {
            0.
        } else {
            ui_layout::sidebar_width(self.ui_preferences.sidebar_collapsed)
        };
        let available_rem =
            ((f32::from(window.viewport_size().width) - sidebar) / rem - 2.5 - 2. * LIST_INSET_REM)
                .max(0.);
        let mut columns = RoomColumns::for_available(available_rem, self.config.compact_layout);
        // 批量模式的操作已移至工具栏，空列不再占用标题空间。
        if self.room_batch_mode {
            columns.ops = 0.;
        }
        let filter_open = self.ui_preferences.room_filter_open;
        let filtering = self.ui_preferences.room_group.is_some()
            || self
                .ui_preferences
                .room_filter
                .active(&self.ui_preferences.room_search);
        let count = if filtering {
            badge(
                format!("{} / {}", visible.len(), self.rooms.len()),
                p.accent,
                p,
            )
            .bg(p.tint)
        } else {
            badge(self.rooms.len().to_string(), p.muted, p)
        };
        let batch_ids = self.room_batch_mode.then(|| {
            // 配置已去重，按钮只需保留绘制时的房间号；无需每次重绘都建有序集合。
            let ids = visible
                .iter()
                .map(|entry| self.rooms[entry.index].source)
                .collect::<Vec<_>>();
            std::rc::Rc::new(ids)
        });
        let room_list = if visible.is_empty() {
            let placeholder = if self.rooms.is_empty() {
                empty(
                    "从第一个直播间开始",
                    "输入房间号或直播间链接，添加后即可监控",
                    IconName::Tv,
                    p,
                )
            } else {
                row()
                    .justify_center()
                    .py_2()
                    .text_sm()
                    .child(text("没有符合当前条件的直播间"))
                    .child(
                        Button::new("show-all-rooms")
                            .small()
                            .link()
                            .label("显示全部")
                            .tooltip("清除搜索词和状态筛选，显示所有监控房间。")
                            .on_click(
                                cx.listener(|ui, _, window, cx| ui.clear_room_filter(window, cx)),
                            ),
                    )
            };
            scroll_area(
                "empty-rooms",
                &self.empty_rooms_scroll,
                div().child(placeholder),
            )
        } else {
            // 筛选结果只含快照下标和状态。固定行高使 GPUI 可以直接定位可见区间。
            let rooms = uniform_list(
                "room-list",
                visible.len(),
                cx.processor(move |ui, range: std::ops::Range<usize>, window, cx| {
                    ui.room_rows(&visible[range], columns, available_rem >= 58., p, window, cx)
                }),
            )
            .size_full()
            .track_scroll(&self.room_scroll);
            crate::ui_scroll::with_vertical_scrollbar(
                "room-list-viewport",
                "room-list-scrollbar",
                &self.room_scroll,
                rooms,
            )
        };
        let rooms = list_frame(col(), p)
            .flex_1()
            .min_h_0()
            .child(
                row()
                    .px_4()
                    .py_2()
                    .gap(if columns.toolbar_labels {
                        rems(0.5)
                    } else {
                        rems(0.25)
                    })
                    .rounded_t_lg()
                    .bg(p.panel)
                    .flex_shrink_0()
                    .child(
                        row()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(text("直播间")),
                            )
                            .child(count),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.room_input)
                                .aria_label("房间号或直播间链接")
                                .disabled(disabled),
                        ),
                    )
                    .child(
                        Button::new("add-room")
                            .primary()
                            .icon(IconName::Plus)
                            .accessibility_label("添加房间")
                            .when(columns.toolbar_labels, |b| b.label("添加"))
                            .tooltip(if self.json_dirty {
                                "请在账号与数据中应用或重置 JSON。"
                            } else {
                                "输入房间号或直播间链接后添加并保存。监控运行中也可添加。"
                            })
                            .disabled(disabled)
                            .on_click(cx.listener(|ui, _, window, cx| ui.add_room(window, cx))),
                    )
                    .child(
                        Button::new("batch-add")
                            .small()
                            .icon(IconName::Copy)
                            .accessibility_label("批量添加房间")
                            .when(columns.toolbar_labels, |b| b.label("批量"))
                            .tooltip("粘贴多个房间号或链接，预览去重结果后添加")
                            .disabled(disabled)
                            .on_click(cx.listener(|ui, _, window, cx| ui.batch_rooms(window, cx))),
                    )
                    .child(
                        Button::new("toggle-room-batch")
                            .small()
                            .icon(IconName::List)
                            .when(columns.toolbar_labels, |b| {
                                b.label(if self.room_batch_mode {
                                    "退出批量"
                                } else {
                                    "批量管理"
                                })
                            })
                            .toggled(self.room_batch_mode)
                            .accessibility_label(if self.room_batch_mode {
                                "退出批量管理"
                            } else {
                                "批量管理直播间"
                            })
                            .tooltip("选择当前筛选结果后，可批量管理开播提醒或移除直播间")
                            .disabled(disabled)
                            .on_click(cx.listener(|ui, _, _, cx| ui.toggle_room_batch(cx))),
                    )
                    .child(self.activity_toolbar(columns, cx))
                    .child(
                        Button::new("toggle-room-filter")
                            .icon(IconName::ListFilter)
                            .accessibility_label("筛选直播间")
                            .aria_expanded(filter_open)
                            .when(columns.toolbar_labels, |b| {
                                b.label(if filtering { "已筛选" } else { "筛选" })
                            })
                            .toggled(filter_open)
                            .tooltip(if filter_open {
                                "收起筛选栏，保留条件。Ctrl+F 聚焦搜索框。"
                            } else {
                                "按名称、房间号或状态筛选。隐藏的房间仍会被监控。Ctrl+F"
                            })
                            .when(filtering || filter_open, |button| {
                                button.bg(p.tint).text_color(p.accent)
                            })
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.ui_preferences.room_filter_open =
                                    !ui.ui_preferences.room_filter_open;
                                ui.preference_write.dirty = true;
                                if ui.ui_preferences.room_filter_open {
                                    ui.room_search.read(cx).focus_handle(cx).focus(window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("toggle-room-fullscreen")
                            .small()
                            .ghost()
                            .icon(if expanded {
                                IconName::Minimize
                            } else {
                                IconName::Maximize
                            })
                            .accessibility_label(if expanded {
                                "退出直播间全屏"
                            } else {
                                "直播间全屏"
                            })
                            .tooltip(if expanded {
                                "退出全屏  Ctrl + Alt + Shift + Enter / Esc"
                            } else {
                                "全屏  Ctrl + Alt + Shift + Enter"
                            })
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.toggle_panel(DashboardPanel::Rooms, window, cx)
                            })),
                    ),
            )
            .when_some(batch_ids, |panel, visible_ids| {
                let selected_visible = visible_ids
                    .iter()
                    .filter(|id| self.room_batch_selection.contains(id))
                    .count();
                panel.child(
                    row()
                        .px_4()
                        .pb_2()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(
                            text(format!(
                                "已选 {selected_visible} 个 / 当前 {} 个",
                                visible_ids.len()
                            ))
                            .text_sm()
                            .text_color(p.muted),
                        )
                        .child(
                            Button::new("room-batch-select-visible")
                                .small()
                                .label("全选当前筛选")
                                .disabled(disabled || visible_ids.is_empty())
                                .on_click(cx.listener({
                                    let ids = visible_ids.clone();
                                    move |ui, _, _, cx| ui.set_room_batch_all(&ids, true, cx)
                                })),
                        )
                        .child(
                            Button::new("room-batch-clear-visible")
                                .small()
                                .label("取消当前筛选")
                                .disabled(disabled || selected_visible == 0)
                                .on_click(cx.listener({
                                    let ids = visible_ids.clone();
                                    move |ui, _, _, cx| ui.set_room_batch_all(&ids, false, cx)
                                })),
                        )
                        .child(
                            Button::new("room-batch-notice-on")
                                .small()
                                .label("开启提醒")
                                .disabled(disabled || selected_visible == 0)
                                .on_click(cx.listener(|ui, _, window, cx| {
                                    ui.batch_update_room_notice(true, window, cx)
                                })),
                        )
                        .child(
                            Button::new("room-batch-notice-off")
                                .small()
                                .label("关闭提醒")
                                .disabled(disabled || selected_visible == 0)
                                .on_click(cx.listener(|ui, _, window, cx| {
                                    ui.batch_update_room_notice(false, window, cx)
                                })),
                        )
                        .child(
                            Button::new("room-batch-remove")
                                .small()
                                .label("移除所选")
                                .disabled(disabled || selected_visible == 0)
                                .on_click(cx.listener(|ui, _, window, cx| {
                                    ui.confirm_batch_remove(window, cx)
                                })),
                        ),
                )
            })
            .when_some(self.removed_room, |panel, (id, _, _)| {
                panel.child(
                    row()
                        .px_4()
                        .pb_1()
                        .text_sm()
                        .text_color(p.muted)
                        .child(text(format!("已移除房间 {id}")))
                        .child(
                            Button::new("undo-room")
                                .small()
                                .link()
                                .label("撤销移除")
                                .disabled(disabled)
                                .tooltip("30 秒内恢复上次移除的房间及开播提醒")
                                .on_click(cx.listener(move |ui, _, window, cx| {
                                    ui.undo_room(id, window, cx)
                                })),
                        ),
                )
            })
            .when(self.json_dirty, |panel| {
                panel.child(
                    row()
                        .px_4()
                        .pb_2()
                        .gap_2()
                        .text_xs()
                        .text_color(p.amber)
                        .child(icon(IconName::LockKeyhole))
                        .child(text(
                            "房间设置已锁定，请在「账号与数据」中应用或重置 JSON。",
                        )),
                )
            })
            .when(filter_open, |panel| {
                panel.child(self.room_filter_bar(filtering, cx))
            })
            .child(room_header_row(
                row()
                    .h_8()
                    .px_3()
                    .gap_2()
                    .flex_shrink_0()
                    .pr_5()
                    .bg(p.soft)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.muted)
                    .when(self.room_batch_mode, |r| {
                        r.child(div().w(rems(1.5)).flex_shrink_0())
                    })
                    .child(
                        div()
                            .w(rems(columns.host))
                            .flex_shrink_0()
                            .child(text("主播")),
                    )
                    .child(div().flex_1().min_w_0().child(text("直播间标题")))
                    .child(
                        div()
                            .w(rems(columns.time))
                            .flex_shrink_0()
                            .child(text("开播时间")),
                    )
                    .child(
                        div()
                            .w(rems(columns.live))
                            .flex_shrink_0()
                            .child(text("直播状态")),
                    )
                    .child(
                        div()
                            .w(rems(columns.connection))
                            .flex_shrink_0()
                            .child(text("连接")),
                    )
                    .child(
                        div()
                            .w(rems(columns.ops))
                            .flex_shrink_0()
                            .when(!self.room_batch_mode, |d| d.child(text("操作"))),
                    ),
            ))
            .child(room_list)
            .child(list_corner_mask(p));
        rooms
    }

    fn log_follow_control(&self, p: Palette, cx: &Context<Self>) -> AnyElement {
        if self.log_following {
            badge("自动跟随中", p.green, p).into_any_element()
        } else {
            Button::new("resume-log-following")
                .small()
                .ghost()
                .label("恢复跟随")
                .accessibility_label("恢复日志自动跟随")
                .tooltip("点击后滚动到最新动态并继续跟随")
                .on_click(cx.listener(|ui, _, _, cx| ui.resume_log_following(cx)))
                .into_any_element()
        }
    }

    fn log_panel(&self, p: Palette, cx: &Context<Self>) -> Div {
        let (icon, label, hint) = if self.expanded_panel == Some(DashboardPanel::Logs) {
            (
                IconName::Minimize,
                "退出日志全屏",
                "退出全屏  Ctrl + Alt + Enter / Esc",
            )
        } else {
            (IconName::Maximize, "日志全屏", "全屏  Ctrl + Alt + Enter")
        };
        list_frame(col(), p)
            .child(
                row()
                    .px_3()
                    .gap_2()
                    .h(rems(2.625))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(text("运行动态")),
                    )
                    .child(badge(
                        format!("{} / {} 条", self.logs.len(), self.config.log_limit),
                        p.accent,
                        p,
                    ))
                    .child(div().flex_1())
                    .child(self.log_follow_control(p, cx))
                    .child(
                        Button::new("open-log-center")
                            .small()
                            .label("历史日志")
                            .tooltip("打开历史日志")
                            .disabled(self.exiting)
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.navigate(ui.page.log_center_entry(), window, cx)
                            })),
                    )
                    .child(
                        Button::new("toggle-log-fullscreen")
                            .small()
                            .ghost()
                            .icon(icon)
                            .accessibility_label(label)
                            .tooltip(hint)
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.toggle_panel(DashboardPanel::Logs, window, cx)
                            })),
                    ),
            )
            .child(self.logs(p, cx))
            .child(list_corner_mask(p))
    }
    fn logs(&self, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        if self.visible_logs().is_empty() {
            return row()
                .id("empty-logs")
                .flex_1()
                .min_h_0()
                .justify_center()
                .gap_2()
                .text_sm()
                .text_color(p.muted)
                .child(icon(IconName::Activity))
                .child(text("启动监控后，这里会显示连接状态和活动进展"));
        }
        let ui = cx.entity();
        let scroll = self.log_scroll.clone();
        let previous_width = scroll.viewport_bounds().size.width;
        let row_height = log_row_height(&self.config);
        let logs = div()
            .size_full()
            .child(
                list(scroll.clone(), move |index, window, cx| {
                    let owner = ui.clone();
                    let ui = ui.read(cx);
                    let Some(line) = ui.visible_logs().get(index) else {
                        return div().into_any_element();
                    };
                    let selected = line.clone();
                    let displayed = data::live_log(line, &ui.shared);
                    let (time, message) = data::log_fields(&displayed);
                    let message = if line.event == LogEvent::Winners {
                        message.lines().next().unwrap_or_default()
                    } else {
                        message
                    };
                    // 按事件分类标记警告，避免把“失败 0”之类的汇总文字误判为新故障。
                    let (label, color) = match line.event {
                        LogEvent::Always => ("警告", p.danger),
                        LogEvent::Win => ("结果", p.green),
                        LogEvent::Winners => ("开奖", p.purple),
                        LogEvent::Skipped => ("跳过", p.amber),
                        LogEvent::Medal => ("勋章", p.accent),
                        LogEvent::Monitor => ("动态", p.muted),
                        LogEvent::Join => ("参与", p.green),
                        LogEvent::Follow => ("关注", p.green),
                        LogEvent::Discovery => ("发现", p.accent),
                        LogEvent::Ended => ("结束", p.muted),
                        LogEvent::RoomStatus => ("房间", p.muted),
                        LogEvent::Room => ("连接", p.muted),
                        LogEvent::Queue(_) => ("排队", p.muted),
                        LogEvent::End(_) if line.restored => ("网络", p.muted),
                        LogEvent::Start(_) => ("请求", p.accent),
                        LogEvent::End(_) => ("状态", p.muted),
                        LogEvent::Response(_) => ("响应", p.muted),
                    };
                    let item = row()
                        .id(("log", line.id))
                        .when(ui.log_center.live_focus == Some(line.id), |row| {
                            row.bg(p.tint)
                        })
                        .w_full()
                        .min_w_0()
                        .min_h(row_height)
                        .flex_shrink_0()
                        .items_center()
                        .px_4()
                        .py_1()
                        .border_t_1()
                        .border_color(p.line)
                        .child(
                            div()
                                .w(rems(8.75))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(p.muted)
                                .child(text(time.to_string())),
                        )
                        .child(badge(label, color, p))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .child(text(message.to_string()))
                                .when(ui.page == Page::LogNetwork, |body| {
                                    body.when_some(line.request, |body, request| {
                                        body.child(
                                            text(data::network_metadata(request))
                                                .text_xs()
                                                .text_color(p.muted),
                                        )
                                    })
                                }),
                        );
                    let button = Button::new(("log-details", line.id))
                        .small()
                        .ghost()
                        .label("详情")
                        .accessibility_label("查看运行动态详情")
                        .tooltip("查看并复制已保留的日志详情，按 Esc 关闭");
                    log_detail_row(
                        ui.detail_focus.row(item, window, cx),
                        p,
                        format!("查看 {time} {label}详情"),
                        button,
                        move |window, cx| {
                            show_log_detail(&selected, &owner, window, cx);
                        },
                    )
                    .into_any_element()
                })
                .size_full(),
            )
            .on_children_prepainted(move |_, _, _| {
                // GPUI 首帧及宽度变化时会丢弃所有高度提示。补全屏外行，保留已测量的行高。
                if scroll.viewport_bounds().size.width != previous_width {
                    scroll.clone().with_uniform_item_height(row_height);
                }
            });
        crate::ui_scroll::with_vertical_scrollbar(
            "logs-viewport",
            "logs-scrollbar",
            &self.log_scroll,
            logs,
        )
    }
    /// 详情、复制和打开均使用同一条结构化记录。仅在点击时格式化完整剪贴板内容。
    fn record_actions(&self, entry: &Rc<RecordRow>, labels: bool, cx: &mut Context<Self>) -> Div {
        let room = entry.record.room;
        let key = entry.record.key();
        let copy = entry.clone();
        let details = entry.clone();
        let join = entry.clone();
        row()
            .gap_1()
            .flex_shrink_0()
            .occlude()
            .when(labels, |row| row.flex_wrap().justify_end())
            .when(matches!(entry.record.status.as_str(),"found"|"skipped") && entry.record.end>crate::model::now(), |row| {
                row.child(Button::new(format!("join-once-{key}")).small().label("免费参与")
                    .tooltip("仅参与这一场。重新核实免费条件和筛选，按当前自动关注设置执行。请先启动监控。")
                    .disabled(self.preview||self.runner.is_none()||self.stopping||self.exiting)
                    .on_click(cx.listener(move |ui,_,_,cx|{
                        cx.stop_propagation();
                        let result=ui.runner.as_ref().context("请先启动监控").and_then(|runner|runner.join_once(&join.record));
                        ui.report(result,"已安排单场核实，请查看记录或运行日志",cx);
                    })))
            })
            .child(
                Button::new(format!("record-details-{key}"))
                    .ghost()
                    .small()
                    .icon(IconName::Info)
                    .accessibility_label("查看抽奖详情")
                    .tooltip("查看抽奖详情和获奖名单。按 Esc 关闭。")
                    .when(labels, |button| button.label("详情"))
                    .on_click(cx.listener(move |ui, _, window, cx| {
                        cx.stop_propagation();
                        show_record(details.clone(), &ui.shared, window, cx);
                    })),
            )
            .child(
                Button::new(format!("copy-record-{key}"))
                    .ghost()
                    .small()
                    .icon(IconName::Copy)
                    .accessibility_label("复制详情")
                    .tooltip("将这条抽奖记录的完整详情复制到剪贴板。")
                    .when(labels, |button| button.label("复制"))
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.display_line()));
                        ui.report(Ok(()), "完整记录已复制", cx);
                    })),
            )
            .child(
                Button::new(format!("open-record-room-{key}"))
                    .ghost()
                    .small()
                    .icon(IconName::ExternalLink)
                    .accessibility_label("打开直播间")
                    .tooltip("打开直播间")
                    .when(labels, |button| button.label("打开直播间"))
                    .disabled(self.preview)
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        cx.stop_propagation();
                        ui.open_room(room, cx);
                    })),
            )
    }
    fn record_color(entry: &RecordRow, p: Palette) -> Hsla {
        match entry.record.status.as_str() {
            "win" => p.green,
            "joined" => p.accent,
            "uncertain" | "result_unknown" | "skipped" => p.amber,
            "rejected" => p.danger,
            "found" => p.blue,
            _ => p.muted,
        }
    }
    /// 宽列表把时间和操作收在标题行，卡片和窄列表共用可换行的底栏。
    fn record_item(
        &self,
        entry: &Rc<RecordRow>,
        mode: ViewMode,
        width: f32,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        #[cfg(test)]
        crate::ui_scroll::BUILT_ITEMS.with(|count| count.set(count.get() + 1));
        let is_card = mode == ViewMode::Cards;
        // 待参与操作和较长的开奖日期会挤压标题，小窗口将操作放在独立一行。
        let inline = !is_card
            && width
                >= if self.page == Page::Pending {
                    760.
                } else {
                    680.
                };
        let compact = self.config.compact_layout;
        let color = Self::record_color(entry, p);
        let key: SharedString = entry.record.key().into();
        let container = if is_card {
            card(p)
                .id(key)
                .px(if compact { rems(0.625) } else { rems(0.875) })
                .py(if compact { rems(0.375) } else { rems(0.625) })
                .when(entry.record.status == "win", |d| d.border_color(p.green))
                .hover(move |style| style.border_color(p.accent).bg(p.soft))
        } else {
            col()
                .id(key)
                .px_3()
                .py(px(if compact { 8. } else { 12. }))
                .border_b_1()
                .border_color(p.line)
                .when(entry.record.status == "win", |d| d.bg(p.wash(p.green)))
                .hover(move |style| style.bg(p.soft))
        };
        let actions = row()
            .gap_2()
            .min_w_0()
            .when(is_card && compact, |bar| bar.gap_1())
            .when(is_card, |bar| bar.mt_auto())
            .when(!inline, |bar| {
                bar.flex_wrap()
                    .justify_between()
                    .pt_1()
                    .border_t_1()
                    .border_color(p.line)
            })
            .child(
                row()
                    .gap_1()
                    .text_xs()
                    .text_color(match entry.record.end.saturating_sub(crate::model::now()) {
                        0 => p.muted,
                        1..=60 if !entry.record.terminal() => p.danger,
                        61..=300 if !entry.record.terminal() => p.amber,
                        _ => color,
                    })
                    .child(icon(IconName::Clock))
                    .child(text(entry.draw_label())),
            )
            .child(
                self.record_actions(entry, !inline && width >= 520., cx)
                    .when(is_card, |buttons| buttons.ml_auto()),
            );
        let mut heading = row()
            .gap_2()
            .min_w_0()
            .child(badge(
                entry.kind_label.clone(),
                if entry.record.kind == "red" {
                    p.danger
                } else {
                    p.accent
                },
                p,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        text(entry.headline())
                            .when(inline, |t| t.truncate())
                            .when(!inline, |t| t.line_clamp(2)),
                    ),
            )
            .child(badge(entry.short_status(), color, p).flex_shrink_0());
        let footer = if inline {
            heading = heading.child(actions.flex_shrink_0());
            None
        } else {
            Some(actions)
        };
        let details = entry.clone();
        self.detail_focus.row(container, window, cx)
            .role(Role::Button)
            .aria_label(format!("查看抽奖详情：{}", entry.headline()))
            .focus_visible(move |style| style.border_color(p.muted))
            .cursor_pointer()
            .on_click(cx.listener(move |ui, event, window, cx| {
                if crate::ui::detail_click(event, window, cx) {
                    show_record(details.clone(), &ui.shared, window, cx);
                }
            }))
            .w_full()
            .min_w_0()
            .gap(if compact { rems(0.25) } else { rems(0.5) })
            .flex_shrink_0()
            .child(heading)
            .when_some(entry.visible_detail(), |item, detail| {
                item.child(
                    text(detail.to_owned())
                        .text_sm()
                        .line_clamp(2)
                        .text_color(p.muted)
                        .when(entry.record.status == "win", |label| {
                            label.text_color(p.green).font_weight(FontWeight::SEMIBOLD)
                        }),
                )
            })
            .when_some(entry.prize_summary(), |item, pool| {
                item.child(
                    text(pool)
                        .text_sm()
                        .line_clamp(2)
                        .font_weight(FontWeight::MEDIUM),
                )
            })
            .child(
                text(entry.summary())
                    .text_xs()
                    .text_color(p.muted)
                    .line_clamp(2),
            )
            .children(footer)
    }
    fn record_view_mode(&self) -> ViewMode {
        match self.page {
            Page::Pending => self.ui_preferences.pending,
            Page::Active => self.ui_preferences.active,
            Page::Ended => self.ui_preferences.ended,
            _ => self.ui_preferences.history,
        }
    }
    fn set_record_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.record_view_mode() == mode {
            return;
        }
        match self.page {
            Page::Pending => self.ui_preferences.pending = mode,
            Page::Active => self.ui_preferences.active = mode,
            Page::Ended => self.ui_preferences.ended = mode,
            _ => self.ui_preferences.history = mode,
        }
        self.record_scroll.top();
        self.save_ui_preferences(cx);
    }
    fn pending_filters(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        p.segment_bar().flex_wrap().children(
            [
                (PendingFilter::All, "全部"),
                (PendingFilter::Unjoined, "未参与"),
                (PendingFilter::Skipped, "已跳过"),
            ]
            .into_iter()
            .map(|(filter, name)| {
                let selected = self.pending_filter == filter;
                p.segment(Button::new(("pending-filter", filter as usize)), selected)
                    .label(format!("{name} {}", self.panels.pending_total(filter)))
                    .tooltip(match filter {
                        PendingFilter::All => {
                            "显示尚未开奖的未参与和已跳过活动。筛选不会提交参与。"
                        }
                        PendingFilter::Unjoined => {
                            "查看刚发现或仅监控的活动。已跳过的活动单独列出。"
                        }
                        PendingFilter::Skipped => {
                            "查看因资格、费用或筛选条件等原因跳过的活动。点击「详情」可查看原因。"
                        }
                    })
                    .on_click(cx.listener(move |ui, _, window, cx| {
                        if ui.pending_filter != filter {
                            ui.pending_filter = filter;
                            ui.record_scroll.top();
                            ui.refresh(window, cx);
                            cx.notify();
                        }
                    }))
            }),
        )
    }
    pub(super) fn remember_record_position(&mut self) {
        let entries = Self::page_entries(&self.panels, self.page, self.pending_filter).0;
        self.record_scroll.remember(|index| {
            entries
                .get(index)
                .map(|row| crate::notification::RecordId::new(&row.record))
        });
    }
    // 分别返回已构建的行和分组总数。搜索后的历史命中数另取自数据库回包，不能从当前页行数推算。
    fn page_entries(
        panels: &RecordPanels,
        page: Page,
        filter: PendingFilter,
    ) -> (&[Rc<RecordRow>], usize) {
        match page {
            Page::Pending => (&panels.pending, panels.pending_total(filter)),
            Page::Active => (&panels.active, panels.active_count),
            Page::Ended => (&panels.ended, panels.ended_count),
            Page::History => (&panels.history, panels.history_count),
            _ => (&[], 0),
        }
    }

    fn record_toolbar(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let (entries, count) = Self::page_entries(&self.panels, self.page, self.pending_filter);
        if self.paged() {
            let query = &self.history_query;
            let generation = self.history_generation;
            let busy = self.history_controls_busy() || self.restore.pending() || self.restore_busy;
            let controls = HistoryToolbar::new(
                query,
                &self.history_result,
                &self.history_search.read(cx).value(),
                busy,
                self.history_error,
            );
            let color = if self.history_error {
                p.danger
            } else if controls.edited {
                p.amber
            } else {
                p.muted
            };
            let wins = query.wins;
            let slot = usize::from(self.page == Page::Ended);
            let tools_open = self.history_tools_open[slot];
            let filters = [
                query.room.is_some(),
                query.days != 0,
                query.kind.is_some(),
                query.status.is_some(),
            ]
            .into_iter()
            .filter(|active| *active)
            .count();
            let status = controls.status;
            let pager = row()
                .gap_1()
                .flex_shrink_0()
                .child(
                    Button::new("history-prev")
                        .small()
                        .ghost()
                        .label("上一页")
                        .disabled(self.exiting || controls.previous.is_none())
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            if let Some(page) = controls.previous {
                                ui.turn_history_page(generation, page, cx);
                            }
                        })),
                )
                .child(
                    text(controls.page)
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(p.muted),
                )
                .child(
                    Button::new("history-next")
                        .small()
                        .ghost()
                        .label("下一页")
                        .disabled(self.exiting || controls.next.is_none())
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            if let Some(page) = controls.next {
                                ui.turn_history_page(generation, page, cx);
                            }
                        })),
                );
            #[cfg(all(test, feature = "room-records-ui-test"))]
            let pager = pager.on_children_prepainted(|cells, _, _| {
                record_detail::room_record_tests::PAGER_ACTIONS.set(cells)
            });
            let search = row().gap_2().flex_wrap()
                    .child(div().flex_1().min_w(px(155.)).child(Input::new(&self.history_search).small()
                        .prefix(icon(IconName::Search)).cleanable(true).aria_label("搜索历史记录").disabled(self.exiting)))
                    .child(Button::new("search-history").small().primary().label("查询")
                        .tooltip("Ctrl+F 聚焦搜索框，按回车从第一页查询。清空后再次查询可取消关键词筛选。")
                        .disabled(self.exiting || (self.history_controls_busy() && !controls.edited))
                        .on_click(cx.listener(|ui, _, window, cx| ui.search_history(ui.history_query.wins, window, cx))))
                    .child(Button::new("wins-history").small().ghost().label("只看中奖").toggled(wins)
                        .when(wins, |b| b.icon(IconName::CircleCheck).bg(p.tint).text_color(p.accent))
                        .tooltip(if wins { "关闭中奖筛选，并应用当前关键词" } else { "仅查询中奖记录，并应用当前关键词" })
                        .disabled(self.exiting)
                        .on_click(cx.listener(|ui, _, window, cx| ui.search_history(!ui.history_query.wins, window, cx))))
                    .child(Button::new("history-tools-toggle").small().ghost()
                        .icon(IconName::ListFilter).aria_expanded(tools_open).toggled(tools_open)
                        .label(match (tools_open, filters) {
                            (true, _) => "收起工具".to_owned(),
                            (false, 0) => "筛选与工具".to_owned(),
                            _ => format!("已筛选 · {filters}"),
                        })
                        .when(filters > 0 || tools_open, |b| b.bg(p.tint).text_color(p.accent))
                        .tooltip("日期、类型、状态筛选与重置，中奖跟进、趋势、导出 CSV。收起保留筛选。")
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            ui.history_tools_open[slot] = !ui.history_tools_open[slot];
                            cx.notify();
                        })))
                    .child(ui_layout::view_switch("record-view-mode", self.record_view_mode(), cx,
                        cx.listener(|ui, mode: &ViewMode, _, cx| ui.set_record_view_mode(*mode, cx))));
            #[cfg(all(test, feature = "room-records-ui-test"))]
            let search = search.on_children_prepainted(|cells, _, _| {
                record_detail::room_record_tests::SEARCH_ACTIONS.set(cells)
            });
            return card(p).px_3().py_2().mx_5().mb_2().flex_shrink_0().gap_2()
                .child(search)
                .when(tools_open, |bar| bar.child(self.history_tools(p, cx).pt_2().border_t_1().border_color(p.line)))
                .child(row().gap_2()
                    .child(div().flex_1().min_w_0().child(text(status.clone()).text_xs().text_color(color)
                        .line_clamp(2).tooltip(move |window, cx| Tooltip::new(status.clone()).build(window, cx))))
                    .child(pager));
        }
        let hint = match self.page {
            Page::Active => "已参与或待确认，等待开奖",
            Page::Ended => "结果未知时，请核对官方记录",
            _ => "本机保留的所有账号记录",
        };
        row()
            .mx_5()
            .mb_2()
            .px_3()
            .py_2()
            .rounded_xl()
            .bg(p.panel)
            .border_1()
            .border_color(p.line)
            .flex_shrink_0()
            .gap_2()
            .flex_wrap()
            .when(self.page == Page::Pending, |r| {
                r.child(self.pending_filters(p, cx))
            })
            .when(self.page != Page::Pending, |r| {
                r.child(badge(format!("共 {count} 条"), p.accent, p))
                    .child(text(hint).text_xs().text_color(p.muted))
            })
            .when(matches!(self.page, Page::Pending | Page::Active), |r| {
                r.child(
                    Button::new("soon-first")
                        .small()
                        .ghost()
                        .label("即将开奖优先")
                        .toggled(self.ui_preferences.soon_first)
                        .when(self.ui_preferences.soon_first, |b| {
                            b.bg(p.tint)
                                .text_color(p.accent)
                                .icon(IconName::CircleCheck)
                        })
                        .tooltip("开启后按开奖时间升序，关闭后按更新时间倒序")
                        .on_click(cx.listener(|ui, _, window, cx| {
                            ui.ui_preferences.soon_first = !ui.ui_preferences.soon_first;
                            ui.preference_write.dirty = true;
                            ui.record_snapshot = None;
                            ui.last_record_page = None;
                            ui.record_scroll.top();
                            ui.refresh(window, cx);
                            cx.notify();
                        })),
                )
            })
            .when(count > entries.len(), |r| {
                r.child(
                    text(format!("显示前 {} 条", entries.len()))
                        .text_xs()
                        .text_color(p.muted),
                )
            })
            .child(
                ui_layout::view_switch(
                    "record-view-mode",
                    self.record_view_mode(),
                    cx,
                    cx.listener(|ui, mode: &ViewMode, _, cx| ui.set_record_view_mode(*mode, cx)),
                )
                .ml_auto(),
            )
    }

    /// 列表和卡片按可见行创建控件；计数和显示上限仍由完整的筛选结果决定。
    fn records(&mut self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let entries = Self::page_entries(&self.panels, self.page, self.pending_filter).0;
        let len = entries.len();
        let mode = self.record_view_mode();
        let scale = ui_layout::font_scale(self.config.ui_font_size);
        let width = (self.content_width(window) - 12.).max(0.) * scale;
        #[cfg(test)]
        let width = crate::ui_scroll::TEST_WIDTH
            .get()
            .map(f32::from)
            .unwrap_or(width);
        let gap = self.config.record_card_gap as f32;
        let (columns, item_width) = if mode == ViewMode::Cards {
            ui_layout::record_grid(width, scale, gap)
        } else {
            (
                1,
                ((width - 2. * LIST_INSET_REM * f32::from(window.rem_size())) / scale).max(0.),
            )
        };
        let height = if mode == ViewMode::Cards {
            170.
        } else if item_width < 680. {
            140.
        } else {
            96.
        };
        if len == 0 {
            // 从最小化恢复时，异步查询尚未完成，保留原阅读位置直到数据返回。
            if !self.paged() || !self.history_busy {
                self.record_scroll.top();
                self.record_scroll
                    .prepare(0, columns, px(height * scale), false);
            }
            let (title, hint) = match (self.page, self.pending_filter) {
                _ if self.paged() && self.restore.pending() => {
                    ("正在恢复参与记录", "恢复完成后会自动查询")
                }
                _ if self.paged() && self.history_error => {
                    ("读取记录失败", "请检查数据目录，点击查询重试")
                }
                _ if self.paged() && self.history_busy => ("正在读取记录", "正在查询本地数据库"),
                _ if self.paged()
                    && self.history_search.read(cx).value().trim() != self.history_query.search =>
                {
                    ("关键词已修改", "按回车或点击「查询」查看新结果")
                }
                _ if self.paged() && self.history_query.wins => {
                    ("没有匹配的中奖记录", "关闭「只看中奖」可查看其他记录")
                }
                _ if self.paged() && self.history_query.filtered() => {
                    ("没有匹配的记录", "请调整筛选条件或重置查询")
                }
                (Page::Pending, PendingFilter::All) => (
                    "暂无待参与抽奖",
                    "未参与和已跳过的活动会显示在这里，开奖后可在「已结束」查看",
                ),
                (Page::Pending, PendingFilter::Unjoined) => {
                    ("暂无未参与抽奖", "仅监控和刚发现的活动会显示在这里")
                }
                (Page::Pending, PendingFilter::Skipped) => (
                    "暂无已跳过抽奖",
                    "被筛选条件或参与资格限制的活动会显示在这里",
                ),
                (Page::Active, _) => (
                    "暂无正在参与的抽奖",
                    "已参与和等待确认的活动会在开奖前显示在这里",
                ),
                (Page::Ended, _) => (
                    "暂无已结束的抽奖",
                    "到达开奖时间后，可在这里查看结果和补查进度",
                ),
                _ => (
                    "还没有抽奖记录",
                    "在工作台添加直播间并启动监控，发现的活动会保存在这里",
                ),
            };
            return col()
                .pr_3()
                .child(card(p).child(empty(title, hint, IconName::Gift, p)));
        }
        // 倒计时更新通常不改变顺序，优先核对原下标。插入或重排后才按记录标识在当前页重新定位。
        let rows =
            self.record_scroll
                .prepare_anchored(len, columns, px(height * scale), |key, index| {
                    let matches = |row: &Rc<RecordRow>| {
                        crate::notification::RecordId::new(&row.record) == key
                    };
                    if entries.get(index).is_some_and(matches) {
                        Some(index)
                    } else {
                        entries.iter().position(matches)
                    }
                });
        let content = self
            .record_scroll
            .render(cx.processor(move |ui, index, window, cx| {
                let entries = Self::page_entries(&ui.panels, ui.page, ui.pending_filter).0;
                let range = crate::ui_scroll::row_range(index, columns, entries.len());
                div()
                    .w_full()
                    .min_w_0()
                    .when(mode == ViewMode::Cards, |row| {
                        row.grid()
                            .grid_cols(columns)
                            .gap(px(gap))
                            .when(index + 1 < rows, |row| row.pb(px(gap)))
                    })
                    .when(mode == ViewMode::List, |row| row.flex().flex_col())
                    .children(
                        entries[range]
                            .iter()
                            .map(|entry| ui.record_item(entry, mode, item_width, p, window, cx)),
                    )
                    .into_any_element()
            }));
        let body = match mode {
            ViewMode::List => list_frame(content, p).child(list_corner_mask(p)),
            ViewMode::Cards => content
                .relative()
                .child(crate::ui_scroll::viewport_corners(Some(p.bg))),
        };
        col()
            .size_full()
            .min_h_0()
            .relative()
            .child(crate::ui_scroll::page_viewport(
                "record-viewport",
                "record-scrollbar",
                &self.record_scroll.state,
                body,
            ))
            .when(self.history_slow, |list| {
                list.child(page_progress("读取中…", p))
            })
    }
    /// 以元数据下标关联编辑器，切换分类只改变可见项目，不重建或丢弃其他分类草稿。
    fn settings_tabs(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let toolbar = self.setting_toolbar(p, cx);
        let searching = self.searching_settings(cx);
        let group_buttons = settings::GROUPS.iter().enumerate().map(|(index, &group)| {
            let selected = !searching && group == self.setting_group;
            let changed = self.dirty
                && settings::SETTINGS
                    .iter()
                    .enumerate()
                    .any(|(i, def)| def.group == group && self.field_changed(i, cx));
            p.segment(Button::new(("group", index)), selected)
                .label(group)
                .when(changed, |b| {
                    b.icon(IconName::Pencil)
                        .accessibility_label(format!("{group}，有未保存的修改"))
                })
                .tooltip(match group {
                    "自动参与" => "设置免费天选、免费红包、自动关注和结束后取关。",
                    "筛选" => "按奖品关键词和开奖前剩余时间筛选活动。",
                    "资格过滤" => "跳过要求关注、勋章、等级或其他身份的活动。",
                    "监控频率" => "调整房间检查周期、请求间隔和弹幕连接数量。",
                    "开奖补查" => "设置开奖后是否主动查询结果，以及查询间隔。",
                    "系统通知" => "选择哪些事件通过 Windows 提醒，并测试通知。",
                    "日志" => "设置工作台日志的内容和条数，以及数据库日志的保留天数。",
                    "界面" => "调整窗口、主题、字体、刷新周期、历史分页和普通历史保留天数。",
                    _ => "切换分类会保留未保存的修改。",
                })
                .on_click(cx.listener(move |ui, _, window, cx| {
                    ui.reset_setting_search(window, cx);
                    ui.setting_group = group;
                    ui.settings_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }))
        });
        col()
            .mx_5()
            .mb_2()
            .flex_shrink_0()
            .gap_1()
            .child(toolbar)
            .child(p.segment_bar().flex_wrap().children(group_buttons))
    }

    fn custom_accent_row(&self, selected: &str, narrow: bool, cx: &mut Context<Self>) -> Div {
        let custom = settings::custom_accent(selected).is_some();
        let dark = cx.theme().mode == ThemeMode::Dark;
        let value = self
            .accent_picker
            .read(cx)
            .value()
            .unwrap_or_else(|| picker_color(selected, dark));
        let hex = value.to_hex();
        let (accent, _, _, tint) = data::accent_colors(&hex, dark);
        row()
            .gap_2()
            .flex_wrap()
            .when(!narrow, |r| r.justify_end())
            .child(
                Button::new("custom-accent")
                    .small()
                    .label("自定义")
                    .tooltip("使用右侧颜色。点击色块可打开调色板。")
                    .toggled(custom)
                    .disabled(self.exiting)
                    .bg(rgb(tint))
                    .text_color(rgb(accent))
                    .when(custom, |b| {
                        b.border_color(rgb(accent)).icon(IconName::CircleCheck)
                    })
                    .on_click(cx.listener(move |ui, _, _, cx| ui.select_accent(hex.clone(), cx))),
            )
            .when(!self.exiting, |r| {
                r.child(
                    ColorSelect::new(&self.accent_picker)
                        .small()
                        .w(rems(10.))
                        .accessibility_label("自定义主题颜色"),
                )
            })
    }

    fn display_tabs(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let tabs = DisplaySection::TABS
            .into_iter()
            .enumerate()
            .map(|(i, (section, label))| {
                let changed = self.dirty
                    && settings::SETTINGS.iter().enumerate().any(|(index, def)| {
                        def.group == "界面"
                            && DisplaySection::for_key(def.key) == section
                            && self.field_changed(index, cx)
                    });
                p.segment(
                    Button::new(("display-section", i)),
                    section == self.display_section,
                )
                .label(label)
                .when(changed, |b| {
                    b.icon(IconName::Pencil)
                        .accessibility_label(format!("{label}，有未保存的修改"))
                })
                .on_click(cx.listener(move |ui, _, window, cx| {
                    gpui_kit::base::TextSelection::clear(window, cx);
                    ui.display_section = section;
                    ui.settings_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }))
            });
        row().flex_wrap().gap_1().flex_shrink_0().children(tabs)
    }

    fn settings(&self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let narrow = self.content_width(window) < 640.;
        let searching = self.searching_settings(cx);
        let display_page = !searching && self.setting_group == "界面";
        let log_page = !searching && self.setting_group == "日志";
        let draft_value = |key: &str| {
            settings::SETTINGS
                .iter()
                .position(|d| d.key == key)
                .map(|i| &self.editors[i])
        };
        let level = match draft_value("log_level") {
            Some(SettingEditor::Choice(value)) => value.as_str(),
            _ => "all",
        };
        let enabled = |key: &str| matches!(draft_value(key), Some(SettingEditor::Bool(true)));
        let mut setting_cards = self.setting_indices(cx)
            .into_iter()
            .filter(|&i| !display_page || DisplaySection::for_key(settings::SETTINGS[i].key) == self.display_section)
            .filter(|&i| searching || settings::SETTINGS[i].section.is_none_or(|s| s == self.log_section))
            .map(|index| {
                let def = &settings::SETTINGS[index];
                let reason = settings::log_inactive_reason(def, level, enabled);
                let disabled = self.exiting || reason.is_some();
                // 短提示复用设置说明的首句，完整说明仍在表单中常驻。
                let help = reason.unwrap_or_else(|| def.help.split_inclusive('。').next().unwrap_or(def.help));
                let editor = match &self.editors[index] {
                    SettingEditor::Bool(checked) => Switch::new(("setting", index))
                        .checked(*checked)
                        .tooltip(help)
                        .accessibility_label(def.label)
                        .disabled(disabled)
                        .on_click(cx.listener(move |ui, checked, _, cx| {
                            if let SettingEditor::Bool(value) = &mut ui.editors[index] {
                                *value = *checked;
                                ui.form_changed(cx);
                            }
                        }))
                        .into_any_element(),
                    SettingEditor::Choice(selected) => {
                        let SettingKind::Choice { options } = def.kind else {
                            unreachable!()
                        };
                        let choices = row()
                            .flex_wrap()
                            .when(!narrow, |row| row.justify_end())
                            .gap_2()
                            .max_w(rems(24.))
                            .children(options.iter().enumerate().map(
                                |(option_index, &(value, label))| {
                                    Button::new(("choice", index * 10 + option_index))
                                        .label(label)
                                        .tooltip(match (def.key, value) {
                                            ("log_level", "all") => "按各项开关输出日志，包括已开启的网络诊断。",
                                            ("log_level", "normal") => "隐藏网络诊断，保留常规事件和重要提示。",
                                            ("log_level", "important") => "保留警告、中奖、关注结果和已开启的参与成功提示。",
                                            _ => help,
                                        })
                                        .small()
                                        .toggled(selected == value)
                                        .when(def.key == "accent_color", |button| {
                                            let (accent, _, _, tint) = data::accent_colors(value, cx.theme().mode == ThemeMode::Dark);
                                            button.bg(rgb(tint)).text_color(rgb(accent))
                                                .when(selected == value, |b| b.border_color(rgb(accent)).icon(IconName::CircleCheck))
                                        })
                                        .when(selected == value && def.key != "accent_color", |button| button.primary())
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |ui, _, _, cx| {
                                            ui.editors[index] = SettingEditor::Choice(value.into());
                                            ui.form_changed(cx);
                                        }))
                                },
                            ));
                        if def.key == "accent_color" {
                            col().gap_2().max_w(rems(24.)).child(choices)
                                .child(self.custom_accent_row(selected, narrow, cx)).into_any_element()
                        } else {
                            choices.into_any_element()
                        }
                    }
                    SettingEditor::Number(input) => div()
                        .id(("number-help", index))
                        .tooltip(move |window, cx| Tooltip::new(help).build(window, cx))
                        .w(rems(8.5)).flex_shrink_0()
                        .child(
                            Input::new(input)
                                .aria_label(def.label)
                                .disabled(disabled),
                        )
                        .into_any_element(),
                    SettingEditor::Text(input) => {
                        let program = def.key == "room_open_program";
                        let field = Textarea::new(input)
                            .aria_label(def.label)
                            .h(px(if program { 52. } else { 86. }))
                            .disabled(disabled);
                        div()
                            .id(("text-help", index))
                            .tooltip(move |window, cx| Tooltip::new(help).build(window, cx))
                            .when(narrow, |d| d.w_full()).when(!narrow, |d| d.w(rems(22.)))
                            .child(if program {
                                row().gap_2().items_center()
                                    .child(div().flex_1().min_w_0().child(field))
                                    .child(Button::new("browse-room-program").small().icon(IconName::FolderOpen)
                                        .label("浏览").disabled(disabled)
                                        .tooltip("选择本地 .exe 播放器。仅填写路径，保存后下次打开直播间生效。")
                                        .on_click(cx.listener(|ui, _, window, cx| ui.browse_room_program(window, cx))))
                                    .into_any_element()
                            } else { field.into_any_element() })
                            .into_any_element()
                    }
                };
                let default = match def.kind {
                    SettingKind::Bool if def.default == "true" => "默认开启".into(),
                    SettingKind::Bool => "默认关闭".into(),
                    SettingKind::Number { min, max: u64::MAX } => format!("整数 ≥ {min} · 默认 {}", def.default),
                    SettingKind::Number { min, max } => format!("整数 {min}–{max} · 默认 {}", def.default),
                    SettingKind::Text { max_chars } => format!("最多 {max_chars} 字 · 默认 {}", if def.default.is_empty() { "留空" } else { def.default }),
                    SettingKind::Choice { options } => format!("默认{}", options.iter().find(|(v, _)| *v == def.default).map_or(def.default, |(_, label)| *label)),
                };
                let error = match (&self.editors[index], def.kind) {
                    (SettingEditor::Number(input), SettingKind::Number { min, max }) if !disabled =>
                        settings::parse_number(def.label, &input.read(cx).value(), min, max).err(),
                    (SettingEditor::Text(input), SettingKind::Text { .. }) if !disabled && def.key == "room_open_program" => {
                        let value = input.read(cx).value();
                        let value = value.trim().trim_matches('"');
                        let mode = settings::SETTINGS.iter().position(|item| item.key == "room_open_mode")
                            .and_then(|mode| self.editors.get(mode))
                            .and_then(|mode| match mode {
                                SettingEditor::Choice(value) => Some(value.as_str()),
                                _ => None,
                            });
                        if mode == Some("browser") {
                            None
                        } else if value.is_empty() {
                            (mode == Some("custom")).then(|| anyhow::anyhow!("自定义程序打开方式需要选择程序路径"))
                        } else {
                            crate::room_open::validate_program_path(value).err()
                        }
                    }
                    _ => None,
                };
                let stack = narrow && matches!(def.kind, SettingKind::Choice { .. } | SettingKind::Text { .. });
                let changed = self.dirty && self.field_changed(index, cx);
                form_row(("setting-card", index), p)
                    .when(stack, |r| r.flex_col().items_stretch().gap_2())
                    .when(def.section.is_some() || !log_page, |r| r.border_t_1().border_color(p.line))
                    .child(col().min_w_0().gap_1().when(!stack, |d| d.flex_1())
                        .child(row().flex_wrap().gap_2()
                            .child(text(def.label).font_weight(FontWeight::SEMIBOLD))
                            .when(searching, |d| d.child(badge(def.section.unwrap_or(def.group), p.accent, p)))
                            .when(changed, |d| d.child(badge("已修改", p.amber, p)))
                            .child(text(default).text_xs().text_color(p.muted)))
                        .child(text(def.help).text_sm().text_color(p.muted).max_w(rems(48.)))
                        .when_some(reason, |d, note| d.child(text(note).text_xs().text_color(p.accent)))
                        .when_some(error, |d, error| d.child(row().gap_1().text_sm().text_color(p.danger)
                            .child(icon(IconName::CircleAlert)).child(text(error.to_string())))))
                    .child(editor).into_any_element()
            }).collect::<Vec<_>>();
        if log_page {
            // 级别始终可见，其余控件复用同一套编辑器、校验和草稿。
            let level_row = setting_cards.remove(0);
            let tabs = settings::LOG_SECTIONS
                .iter()
                .enumerate()
                .map(|(index, &section)| {
                    let changed = self.dirty
                        && settings::SETTINGS.iter().enumerate().any(|(i, def)| {
                            def.section == Some(section) && self.field_changed(i, cx)
                        });
                    Button::new(("log-section", index))
                        .small()
                        .label(section)
                        .toggled(section == self.log_section)
                        .when(changed, |b| {
                            b.icon(IconName::Pencil)
                                .accessibility_label(format!("{section}，有未保存的修改"))
                        })
                        .tooltip(match section {
                            "常规事件" => "选择要记录的监控、抽奖和勋章事件。",
                            "网络诊断" => "排查请求、排队和响应。日志详细程度需选「全部」。",
                            _ => "设置工作台显示、运行日志保存与清理、业务摘要保留天数。",
                        })
                        .when(section == self.log_section, |b| b.primary())
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            ui.log_section = section;
                            ui.settings_scroll.set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        }))
                });
            let hint = match level {
                _ if self.log_section == "保留与显示" => {
                    "工作台条数只限制内存显示。已保存的运行日志始终受空间上限限制。"
                }
                "normal" => "常规以上会隐藏网络诊断。",
                "important" => "仅重要保留警告、中奖、关注结果及已开启的参与成功提示。",
                _ => "全部按各项开关输出。",
            };
            let panel = form_panel(p)
                .child(level_row)
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .py_3()
                        .children(tabs)
                        .child(div().text_sm().text_color(p.ink).child(text(hint))),
                )
                .children(setting_cards);
            setting_cards = vec![panel.into_any_element()];
        } else {
            let panel = form_panel(p)
                .when(!display_page, |panel| {
                    panel.child(
                        section_heading(
                            IconName::Settings2,
                            if searching {
                                "全部分类中的匹配项"
                            } else {
                                self.setting_group
                            },
                            p,
                        )
                        .py_1()
                        .child(badge(
                            format!("{} 项", setting_cards.len()),
                            p.muted,
                            p,
                        )),
                    )
                })
                .when(setting_cards.is_empty(), |d| {
                    d.child(
                        text("没有匹配项，请更换关键词或重置筛选")
                            .py_3()
                            .text_color(p.muted),
                    )
                })
                .children(setting_cards);
            setting_cards = vec![panel.into_any_element()];
        }
        col().w_full().gap_3()
            .when(display_page, |d| d.child(self.display_tabs(p, cx))
                .when(self.display_section == DisplaySection::Appearance, |d| d.child(self.display_presets(p, cx)))
                .when(self.display_section == DisplaySection::Window, |d| d.child(self.window_presets(p, cx))))
            .children(setting_cards)
            .when(!searching && self.setting_group == "系统通知", |div| {
                let buttons = row().flex_wrap().gap_2()
                    .child(
                        Button::new("test-notice")
                            .icon(IconName::Bell)
                            .label("发送测试通知")
                            .tooltip("测试使用已保存的声音和时长，显示受勿扰模式影响。点击通知返回这里。")
                            .disabled(self.preview || self.exiting)
                            .on_click(cx.listener(|ui, _, _, cx| ui.test_notice(cx))),
                    )
                    .child(
                        Button::new("test-notice-image")
                            .icon(IconName::Image)
                            .label("发送图片测试通知")
                            .tooltip("用本地生成的示例图片测试带图通知，点击通知返回这里。")
                            .disabled(self.preview || self.exiting)
                            .on_click(cx.listener(|ui, _, _, cx| ui.test_notice_image(cx))),
                    );
                #[cfg(test)]
                let buttons = buttons.on_children_prepainted(|items, _, _| render_tests::NOTICE_BUTTONS.set(items));
                div.child(buttons)
            })
    }

    // 事件提醒沿用系统通知的跳转目标，普通操作提示仍打开运行动态。
    fn open_feedback_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.exiting || self.footer.current.is_none() {
            return;
        }
        self.footer.hover(false, Instant::now());
        let feedback = self
            .footer
            .current
            .take_if(|f| f.kind != FeedbackKind::Waiting);
        if let Some(target) = feedback.and_then(|f| f.target) {
            self.activate_notice(target, window, cx);
            cx.notify();
            return;
        }
        self.navigate(Page::Dashboard, window, cx);
        if self.expanded_panel != Some(DashboardPanel::Logs) {
            self.toggle_panel(DashboardPanel::Logs, window, cx);
        } else {
            self.workspace_focus.focus(window, cx);
        }
        self.resume_log_following(cx);
    }

    fn page_feedback(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let feedback = self.footer.current.as_ref()?;
        let error = feedback.is_error();
        let action = feedback_action(feedback.target);
        let symbol = match feedback.kind {
            FeedbackKind::Info if feedback.target.is_some() => IconName::Bell,
            FeedbackKind::Info => IconName::CircleCheck,
            FeedbackKind::Waiting => IconName::Hourglass,
            FeedbackKind::Warning | FeedbackKind::Error => IconName::CircleAlert,
        };
        let message = feedback.message.clone();
        let content = row()
            .id("open-feedback-logs")
            .min_w_0()
            .gap_2()
            .when(!self.exiting, |d| {
                d.role(Role::Button)
                    .aria_label(format!("{message}，{action}"))
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .rounded_md()
                    .hover(|style| style.bg(p.soft))
                    .focus_visible(|style| style.bg(p.tint).underline())
                    .tooltip({
                        let hint = format!("{message}\n点击{action}");
                        move |window, cx| Tooltip::new(hint.clone()).build(window, cx)
                    })
                    .on_click(cx.listener(|ui, event, window, cx| {
                        if crate::ui::detail_click(event, window, cx) {
                            ui.open_feedback_logs(window, cx);
                        }
                    }))
                    .on_key_down(cx.listener(|ui, event: &KeyDownEvent, window, cx| {
                        if crate::ui::detail_key(event, window, cx) {
                            ui.open_feedback_logs(window, cx);
                        }
                    }))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(if error { p.danger } else { p.accent })
                    .child(icon(symbol)),
            )
            .child(
                div()
                    .id("footer-feedback")
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(if error { p.danger } else { p.ink })
                    .child(text(message.replace(['\r', '\n'], " "))),
            );
        // 关闭按钮与跳转区域平级，关闭事件不会触发页面切换。
        let toast = row()
            .id("footer-bar")
            .role(if error { Role::Alert } else { Role::Status })
            .on_hover(cx.listener(|ui, hovered: &bool, _, _| {
                ui.footer.hover(*hovered, Instant::now());
            }))
            .min_w_0()
            .gap_2()
            .bg(p.panel)
            .border_color(p.line)
            .child(content)
            // 仅提示卡片拦截鼠标。定位层不参与布局，两侧仍可操作下方页面。
            .occlude()
            .max_w(rems(32.))
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .shadow_md()
            .when(feedback.kind != FeedbackKind::Waiting, |bar| {
                bar.child(
                    Button::new("dismiss-feedback")
                        .ghost()
                        .small()
                        .icon(IconName::X)
                        .accessibility_label("关闭提示")
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.footer.current = None;
                            ui.footer.hovered_since = None;
                            cx.notify();
                        })),
                )
            });
        Some(
            row()
                .absolute()
                .top_2()
                .left_4()
                .right_4()
                .justify_center()
                .child(toast)
                .into_any_element(),
        )
    }

    fn page_body(&self, body: impl IntoElement, p: Palette, cx: &mut Context<Self>) -> Div {
        let area = col()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_0()
            .child(body)
            .children(self.page_feedback(p, cx))
            .when(self.page == Page::Settings, |d| {
                d.child(self.settings_actions(p, cx))
            });
        #[cfg(test)]
        let area = area.on_children_prepainted(|items, _, _| render_tests::PAGE_BOUNDS.set(items));
        area
    }

    fn settings_actions(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        row()
            .justify_between()
            .flex_shrink_0()
            .px_5()
            .py_2()
            .bg(p.panel)
            .border_t_1()
            .border_color(p.line)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_color(if self.dirty || self.json_dirty {
                        p.amber
                    } else {
                        p.muted
                    })
                    .child(text(if self.json_dirty {
                        "请先在账号与数据中应用或重置 JSON"
                    } else if self.dirty {
                        if self.preview {
                            "有未应用的修改 · Ctrl+S 应用到预览"
                        } else {
                            "有未保存的修改 · Ctrl+S 保存全部"
                        }
                    } else {
                        if self.preview {
                            "仅在本次预览中生效"
                        } else {
                            "所有修改均已保存"
                        }
                    })),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        Button::new("discard-settings")
                            .ghost()
                            .label("放弃修改")
                            .tooltip("恢复所有分类的已保存设置。高级 JSON 草稿会保留。")
                            .disabled(!self.dirty || self.exiting)
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.sync_form(window, cx);
                                ui.report(Ok(()), "已恢复保存的设置", cx);
                            })),
                    )
                    .child(
                        Button::new("save-settings")
                            .primary()
                            .icon(IconName::Save)
                            .label(if self.preview {
                                "应用到预览"
                            } else {
                                "保存全部设置"
                            })
                            .tooltip(if self.json_dirty {
                                "高级 JSON 有修改，请先应用或重置 JSON。"
                            } else if self.preview {
                                "将所有分类的修改应用到本次预览，关闭后失效。"
                            } else {
                                "校验并保存所有分类的修改。监控运行时也能更新设置。Ctrl+S"
                            })
                            .disabled(
                                self.exiting
                                    || self.restore_busy
                                    || self.stopping
                                    || self.json_dirty,
                            )
                            .on_click(
                                cx.listener(|ui, _, window, cx| ui.save_settings(window, cx)),
                            ),
                    ),
            )
    }

    fn window_presets(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        card(p)
            .p_3()
            .flex_row()
            .items_center()
            .flex_wrap()
            .justify_between()
            .flex_shrink_0()
            .child(text("窗口尺寸预设").font_weight(FontWeight::SEMIBOLD))
            .child(
                row().flex_wrap().gap_2().children(
                    [
                        ("紧凑 · 1000 × 720", 1000, 720),
                        ("默认 · 1200 × 820", 1200, 820),
                        ("宽屏 · 1440 × 900", 1440, 900),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (label, width, height))| {
                        Button::new(("window-preset", index))
                            .label(label)
                            .tooltip("填写窗口宽度和高度。应用设置后才会调整窗口。")
                            .small()
                            .disabled(self.exiting)
                            .on_click(cx.listener(move |ui, _, window, cx| {
                                for (editor, def) in ui.editors.iter().zip(settings::SETTINGS) {
                                    let value = match def.key {
                                        "window_width" => width,
                                        "window_height" => height,
                                        _ => continue,
                                    };
                                    if let SettingEditor::Number(input) = editor {
                                        input.update(cx, |input, cx| {
                                            input.set_value(value.to_string(), window, cx)
                                        });
                                    }
                                }
                                ui.form_changed(cx);
                            }))
                    }),
                ),
            )
    }
    fn login_controls(&self, p: Palette, active: bool, cx: &mut Context<Self>) -> Div {
        use crate::login::{Method, Step};
        let locked = active || self.preview;
        let message = if self.preview {
            "示例预览不连接账号"
        } else if !self.health.message.is_empty() {
            &self.health.message
        } else if !self.account.is_empty() {
            &self.account
        } else {
            "登录报错时自动核验，也可手动检查"
        };
        let checking = self.health.checking.is_some();
        let mut panel = col().gap_3().child(
            row()
                .flex_wrap()
                .justify_between()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(if self.health.expired {
                    p.wash(p.amber)
                } else {
                    p.soft
                })
                .child(
                    div()
                        .text_sm()
                        .text_color(if self.health.expired { p.amber } else { p.ink })
                        .child(text(message.to_owned())),
                )
                .child(
                    Button::new("check-login")
                        .small()
                        .icon(IconName::RefreshCw)
                        .label(if checking {
                            "检查中…"
                        } else {
                            "检查登录状态"
                        })
                        .disabled(checking || self.preview || self.exiting)
                        .on_click(cx.listener(|ui, _, _, cx| ui.check_login(cx))),
                ),
        );
        let Some(login) = &self.sign_in else {
            return panel
                .child(
                    row()
                        .flex_wrap()
                        .child(
                            Button::new("login-page")
                                .primary()
                                .icon(IconName::ExternalLink)
                                .label("B 站官网登录")
                                .disabled(locked)
                                .on_click(
                                    cx.listener(|ui, _, _, cx| ui.begin_login(Method::Web, cx)),
                                ),
                        )
                        .child(
                            Button::new("scan-login")
                                .icon(IconName::QrCode)
                                .label("扫码登录")
                                .disabled(locked)
                                .on_click(
                                    cx.listener(|ui, _, _, cx| ui.begin_login(Method::Scan, cx)),
                                ),
                        ),
                )
                .child(div().text_xs().text_color(p.muted).child(text(
                    "可用官网窗口或手机扫码登录。核对账号并确认保存后才会替换本机凭据。",
                )));
        };
        let method = login.method;
        let mut controls = row().flex_wrap();
        match &login.step {
            Step::Loading if method == Method::Web => {
                panel = panel.child(text("正在打开 B 站官网登录窗口…"))
            }
            Step::Loading => panel = panel.child(text("正在向 B 站申请登录二维码…")),
            Step::Web => {
                panel = panel.child(text(
                    "请在官网完成登录，点击窗口上方的「核对账号」。离开本页将取消登录。",
                ))
            }
            Step::Scan(code) => {
                let code = code.clone();
                let edge = (code.width() + 8) as f32 * 4.;
                // 保持四格白边和整数格宽，不把二维码写入图片缓存。
                let qr = canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        window.paint_quad(fill(bounds, white()));
                        for y in 0..code.width() {
                            for x in 0..code.width() {
                                if code[(x, y)] == qrcode::Color::Dark {
                                    let pos = bounds.origin
                                        + point(px((x + 4) as f32 * 4.), px((y + 4) as f32 * 4.));
                                    window.paint_quad(fill(
                                        Bounds::new(pos, size(px(4.), px(4.))),
                                        black(),
                                    ));
                                }
                            }
                        }
                    },
                )
                .size(px(edge))
                .flex_shrink_0();
                panel = panel.child(
                    row().flex_wrap().child(qr).child(
                        col()
                            .gap_2()
                            .child(text("用哔哩哔哩 App 扫码并确认"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(p.muted)
                                    .child(text("请勿分享二维码。离开本页将取消登录。")),
                            ),
                    ),
                );
            }
            Step::Confirm => panel = panel.child(text("已扫码，请在手机上确认登录")),
            Step::Verifying => panel = panel.child(text("正在核验登录账号…")),
            Step::Failed(message) => {
                panel = panel.child(div().text_color(p.amber).child(text(message.clone())))
            }
            Step::Ready(candidate) => {
                panel = panel
                    .child(text(format!("待保存账号 · {}", candidate.label)))
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child(text("保存将替换本机账号并清空勋章墙弹幕草稿。")),
                    );
                controls = controls.child(
                    Button::new("save-login")
                        .primary()
                        .label("确认并加密保存")
                        .disabled(locked)
                        .on_click(
                            cx.listener(|ui, _, window, cx| ui.save_cookie(true, window, cx)),
                        ),
                );
            }
        }
        panel.child(
            controls
                .when(matches!(login.step, Step::Failed(_) | Step::Scan(_)), |r| {
                    r.child(
                        Button::new("refresh-login")
                            .label(if method == Method::Web {
                                "重新打开官网"
                            } else {
                                "刷新二维码"
                            })
                            .disabled(locked)
                            .on_click(cx.listener(move |ui, _, _, cx| ui.begin_login(method, cx))),
                    )
                })
                .child(
                    Button::new("cancel-login")
                        .ghost()
                        .label("取消登录")
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.sign_in = None;
                            cx.notify();
                        })),
                ),
        )
    }

    fn select_account_tab(&mut self, tab: AccountTab, window: &mut Window, cx: &mut Context<Self>) {
        gpui_kit::base::TextSelection::clear(window, cx);
        self.account_tab = tab;
        self.account_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn account_tab_changed(&self, tab: AccountTab, cx: &App) -> bool {
        match tab {
            AccountTab::Json => self.json_dirty,
            AccountTab::WebDav => self.webdav.dirty(cx),
            AccountTab::Sync => self.backup_sync.saved.as_ref() != Some(&self.backup_sync.draft),
            _ => false,
        }
    }

    fn account_tabs(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let tabs = [
            (AccountTab::Login, "账号登录"),
            (AccountTab::Config, "配置与数据"),
            (AccountTab::Backup, "本机备份"),
            (AccountTab::WebDav, "WebDAV"),
            (AccountTab::Sync, "备份内容与同步"),
            (AccountTab::Restore, "数据库恢复"),
            (AccountTab::Json, "高级 JSON"),
        ];
        let buttons = tabs.into_iter().enumerate().map(|(index, (tab, label))| {
            let changed = self.account_tab_changed(tab, cx);
            p.segment(Button::new(("account-tab", index)), self.account_tab == tab)
                .label(label)
                .when(changed, |button| {
                    button
                        .icon(IconName::Pencil)
                        .accessibility_label(format!("{label}，有未保存的修改"))
                })
                .on_click(cx.listener(move |ui, _, window, cx| {
                    ui.select_account_tab(tab, window, cx);
                }))
        });
        let bar = p.segment_bar().flex_wrap().children(buttons);
        #[cfg(test)]
        let bar = bar.on_children_prepainted(|items, _, _| render_tests::ACCOUNT_TABS.set(items));
        col().mx_5().mb_2().flex_shrink_0().child(bar)
    }

    fn json_actions(&self, cx: &mut Context<Self>) -> Div {
        let actions = action_row()
            .child(
                Button::new("save-json")
                    .primary()
                    .icon(IconName::Search)
                    .label("校验并预览 JSON")
                    .disabled(self.exiting || self.restore_busy || self.stopping || self.dirty)
                    .tooltip(if self.dirty {
                        "请先保存或放弃偏好设置中的修改。"
                    } else {
                        "预览差异，确认后才替换配置。取消保留草稿。"
                    })
                    .on_click(cx.listener(|ui, _, window, cx| ui.save_json(false, window, cx))),
            )
            .child(
                Button::new("save-json-as")
                    .icon(IconName::Save)
                    .label(if self.json_saving {
                        "正在另存…"
                    } else {
                        "另存为本地 JSON…"
                    })
                    .disabled(self.json_save_as_disabled())
                    .tooltip(if self.preview {
                        "示例预览不写入本地文件。"
                    } else {
                        "选择新文件，原样保存当前文本，不校验、不应用，也不覆盖已有文件。分享前请检查敏感内容。"
                    })
                    .on_click(cx.listener(|ui, _, _, cx| ui.save_json_as(cx))),
            );
        #[cfg(test)]
        let actions = actions
            .on_children_prepainted(|items, _, _| render_tests::JSON_ACTIONS.set(items));
        actions
    }

    fn account(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let active = self.runner.is_some()
            || self.medal_panel.read(cx).busy()
            || self.exiting
            || self.restore_busy;
        let heading = |name, title| section_heading(name, title, p);
        let page = col().w_full().gap_3().max_w(rems(72.)).mx_auto().when(
            active && matches!(self.account_tab, AccountTab::Login | AccountTab::Config),
            |page| {
                page.child(
                    row()
                        .rounded_lg()
                        .bg(p.wash(p.amber))
                        .text_color(p.amber)
                        .px_4()
                        .py_2()
                        .text_sm()
                        .child(icon(IconName::LockKeyhole))
                        .child(text("暂停监控并结束勋章任务后，即可更新账号或导入配置。")),
                )
            },
        );
        let panel = card(p).p_4().gap_3();
        page.child(match self.account_tab {
            AccountTab::Login => panel
                .child(heading(IconName::UserRound, "账号登录").flex_wrap()
                    .child(badge("Windows DPAPI 加密", p.green, p).ml_auto()))
                .child(self.login_controls(p, active, cx))
                .when(self.sign_in.is_none(), |form| form
                .child(div().pt_3().border_t_1().border_color(p.line).text_sm().font_weight(FontWeight::MEDIUM).child(text("手动输入 Cookie")))
                .child(Input::new(&self.cookie_input).aria_label("账号 Cookie").mask_toggle().disabled(active || self.preview))
                .child(row().justify_between().flex_wrap()
                    .child(div().text_xs().text_color(p.muted).child(text("保存成功后自动清空输入，导出配置不含 Cookie。")))
                    .child(Button::new("save-cookie").icon(IconName::LockKeyhole).label("加密保存账号").disabled(active || self.preview)
                        .tooltip("替换本机保存的账号凭据，并清空勋章墙的弹幕草稿。\n请先暂停监控并结束勋章任务。")
                        .on_click(cx.listener(|ui, _, window, cx| ui.save_cookie(false, window, cx)))))),
            AccountTab::Config => panel
                .child(heading(IconName::Upload, "导入配置"))
                .child(div().text_sm().text_color(p.muted).child(text("支持桌面配置或脚本 JSON。先预览差异，再选择仅合并房间或替换配置。请核对自动参与和关注开关。")))
                .child(action_row().child(div().flex_1().min_w(rems(14.)).child(Input::new(&self.import_input).aria_label("配置文件路径").disabled(active)))
                    .child(Button::new("browse-config").icon(IconName::FolderOpen).label("浏览").disabled(active)
                        .tooltip("仅填写路径，选择文件后可预览差异。")
                        .on_click(cx.listener(|ui, _, window, cx| ui.browse_config(window, cx))))
                    .child(Button::new("import-config").icon(IconName::Upload).label("预览导入").disabled(active || self.dirty || self.json_dirty)
                        .tooltip("先预览差异，可仅合并房间或确认替换配置。\n请先暂停监控、结束勋章任务并处理未保存的修改。")
                        .on_click(cx.listener(|ui, _, window, cx| {
                            let path = ui.import_input.read(cx).value().to_string();
                            ui.import_path(Path::new(path.trim()), window, cx);
                        }))))
                .when(self.dirty || self.json_dirty, |d| d.child(text("有未保存的修改，处理偏好设置和 JSON 草稿后可导入配置。")
                    .text_sm().text_color(p.amber)))
                .child(heading(IconName::Database, "导出与本地数据").pt_3().border_t_1().border_color(p.line))
                .child(action_row().child(Button::new("export-config").icon(IconName::Download).label("导出已保存配置").disabled(self.preview || self.exiting || self.restore_busy)
                        .tooltip("已有导出时另存带时间戳的副本，不覆盖旧文件。\n只导出已保存的配置，不含账号凭据、草稿或抽奖记录。")
                        .on_click(cx.listener(|ui, _, _, cx| ui.export(cx))))
                    .child(Button::new("storage-usage").label("数据占用").disabled(self.preview || self.exiting || self.restore_busy)
                        .on_click(cx.listener(|ui, _, window, cx| ui.show_storage(window,cx))))
                    .child(Button::new("open-data").icon(IconName::FolderOpen).label("打开数据目录").disabled(self.preview || self.exiting || self.restore_busy)
                        .tooltip("在资源管理器中查看配置、导出文件和本地记录。请勿分享整个目录。")
                        .on_click(cx.listener(|ui, _, _, cx| ui.open_data(cx))))),
            AccountTab::Backup => panel
                .child(heading(IconName::Database, "本机备份"))
                .child(text("在「备份内容与同步」选择要打包的数据。每次备份还会保留完整数据库副本，可在「数据库恢复」中预览。").text_sm().text_color(p.muted))
                .child(action_row().child(Button::new("backup-data").primary().icon(IconName::Download).label(if self.backup_busy || self.backup_sync.busy {"备份中…"}else{"按已保存内容备份"}).disabled(self.preview || self.exiting || self.data_directory_gate(cx).backup_controls_blocked())
                    .tooltip("生成所选内容的 .blb 包，并保留完整 .db 安全副本。登录凭据永不进入包。")
                    .on_click(cx.listener(|ui,_,_,cx|ui.backup_database(cx))))
                    .child(Button::new("choose-backup-content").small().ghost().label("选择备份内容")
                        .on_click(cx.listener(|ui, _, window, cx| ui.select_account_tab(AccountTab::Sync, window, cx)))))
                .child(self.backup_controls(p, cx)),
            AccountTab::WebDav => panel
                .child(heading(IconName::Upload, "WebDAV"))
                .child(self.webdav_controls(p, cx)),
            AccountTab::Sync => panel
                .child(heading(IconName::Database, "备份包与同步"))
                .child(self.backup_sync_controls(p, cx)),
            AccountTab::Restore => panel
                .child(heading(IconName::Clock, "恢复本机数据库"))
                .child(self.restore_controls(p, cx)),
            AccountTab::Json => panel
                .child(heading(IconName::Settings2, "高级 JSON 编辑器").flex_wrap()
                    .child(if self.json_dirty { badge("有未应用修改", p.amber, p) } else { badge("与已保存配置一致", p.accent, p) })
                    .child(Button::new("reset-json").ml_auto().small().ghost().label("重置为已保存配置").disabled(self.exiting || self.restore_busy)
                        .tooltip("丢弃 JSON 草稿，重新载入当前生效的配置。保留偏好设置草稿。")
                        .on_click(cx.listener(|ui, _, window, cx| { ui.sync_json(window, cx); cx.notify(); }))))
                .child(text(if self.dirty {
                    "偏好设置有未保存修改，请先保存或放弃后再应用 JSON。"
                } else { "确认应用后会替换配置、同步偏好设置并更新监控房间。另存为只保存编辑区原文，不应用修改。" })
                    .text_sm().text_color(if self.dirty { p.amber } else { p.muted }))
                .child(Textarea::new(&self.json_input).aria_label("配置 JSON").h(px(300.)).disabled(self.exiting || self.restore_busy))
                .child(self.json_actions(cx)),
        })
    }
}
impl Render for LotteryApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 挂起时提供空树，使旧帧和图片可被回收；恢复时从保留的交互状态重建。
        if self.ui_suspended {
            return div().size_full().into_any_element();
        }
        let p = Palette::new(cx);
        let short = window.viewport_size().height < window.rem_size() * 46.;
        let root = col()
            .size_full()
            .overflow_hidden()
            .gap_0()
            .bg(p.bg)
            .text_color(p.ink)
            .font_family("Microsoft YaHei UI")
            .track_focus(&self.workspace_focus)
            .capture_key_down(cx.listener(|ui, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if window.has_active_dialog(cx) || ui.exiting {
                    return;
                }
                if key.modifiers
                    == (Modifiers {
                        control: true,
                        ..Default::default()
                    })
                {
                    match key.key.as_str() {
                        "k" => {
                            if !event.is_held {
                                ui.focus_search(window, cx);
                            }
                        }
                        "b" if ui.expanded_panel.is_none() => {
                            if !event.is_held {
                                ui.toggle_sidebar(cx);
                            }
                        }
                        "s" if ui.page == Page::Settings && !ui.stopping && !ui.json_dirty => {
                            if !event.is_held {
                                ui.save_settings(window, cx);
                            }
                        }
                        "f" if ui.page == Page::Dashboard
                            && ui.expanded_panel != Some(DashboardPanel::Logs) =>
                        {
                            if !ui.ui_preferences.dashboard.rooms && ui.expanded_panel.is_none() {
                                ui.toggle_panel(DashboardPanel::Rooms, window, cx);
                            }
                            if !ui.ui_preferences.room_filter_open {
                                ui.ui_preferences.room_filter_open = true;
                                ui.preference_write.dirty = true;
                                cx.notify();
                            }
                            ui.room_search.read(cx).focus_handle(cx).focus(window, cx);
                        }
                        "f" if ui.paged() => ui
                            .history_search
                            .read(cx)
                            .focus_handle(cx)
                            .focus(window, cx),
                        "f" if ui.page == Page::Settings => ui
                            .setting_search
                            .read(cx)
                            .focus_handle(cx)
                            .focus(window, cx),
                        "f" if matches!(
                            ui.page,
                            Page::LogArchive | Page::LogCenter | Page::LogNetwork
                        ) =>
                        {
                            ui.focus_log_search(window, cx)
                        }
                        "f" if ui.page == Page::Medals => ui
                            .medal_panel
                            .update(cx, |panel, cx| panel.focus_search(window, cx)),
                        _ => return,
                    }
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                let Some(panel) =
                    DashboardPanel::shortcut(&key.key, key.modifiers, ui.expanded_panel)
                else {
                    return;
                };
                if ui.page == Page::Dashboard {
                    cx.stop_propagation();
                    window.prevent_default();
                    if !event.is_held {
                        ui.toggle_panel(panel, window, cx);
                    }
                }
            }))
            .child(self.title_bar(p));
        // 隐藏测试窗口在 Windows 上可能没有可用的客户区。
        #[cfg(test)]
        let actual_viewport = {
            #[cfg(feature = "room-records-ui-test")]
            {
                record_detail::room_record_tests::ACTUAL_VIEWPORT.get()
            }
            #[cfg(not(feature = "room-records-ui-test"))]
            {
                false
            }
        };
        #[cfg(test)]
        let root = if live_time_tests::ACTIVE.get() {
            root.w(window.viewport_size().width)
                .h(window.viewport_size().height)
                .flex_shrink_0()
        } else if render_tests::MEDAL_ACTUAL_VIEWPORT.get() && self.page == Page::Medals {
            root.w(window.viewport_size().width)
                .h(window.viewport_size().height)
                .flex_shrink_0()
        } else if actual_viewport {
            root.w(window.viewport_size().width)
                .h(window.viewport_size().height)
                .flex_shrink_0()
        } else if LOG_TEST_ACTUAL_VIEWPORT.get() {
            root.w(window.viewport_size().width)
                .h(window.viewport_size().height)
                .flex_shrink_0()
        } else if render_tests::WEBDAV_MINIMUM_VIEWPORT.get() {
            root.w(px(960.)).h(px(640.)).flex_shrink_0()
        } else if matches!(
            self.page,
            Page::LogCenter | Page::LogArchive | Page::LogNetwork
        ) || (matches!(self.page, Page::Dashboard | Page::Settings | Page::Tools)
            && self.config.ui_font_size == crate::model::MAX_UI_FONT_SIZE)
        {
            root.w(px(crate::model::MIN_WINDOW_WIDTH as f32))
                .h(px(crate::model::MIN_WINDOW_HEIGHT as f32))
                .flex_shrink_0()
        } else {
            root.w(px(1200.)).h(px(820.)).flex_shrink_0()
        };
        let mut room_count = self.sidebar_room_count;
        let body = match self.page {
            Page::Dashboard if self.expanded_panel == Some(DashboardPanel::Logs) => {
                self.log_panel(p, cx).flex_1().min_h_0()
            }
            Page::Dashboard => {
                let panel = self.dashboard(p, window, cx);
                if let Some((_, visible)) = &self.room_rows_cache {
                    room_count = visible.len();
                }
                panel
            }
            Page::LogCenter | Page::LogArchive | Page::LogNetwork => self.log_center_view(p, cx),
            Page::Pending | Page::Active | Page::Ended | Page::History => {
                self.records(p, window, cx)
            }
            Page::Account => self.account(p, cx),
            Page::Settings => self.settings(p, window, cx),
            Page::Medals => col()
                .h_full()
                .min_h_0()
                .child(
                    row().flex_shrink_0().justify_end().pb_1().child(
                        Button::new("medal-batch-manage")
                            .small()
                            .label("批量管理勋章主播")
                            .accessibility_label("批量管理勋章主播")
                            .tooltip("预览勾选主播的直播间、提醒、分组和活动记录")
                            .disabled(self.preview || self.exiting)
                            .on_click(
                                cx.listener(|ui, _, window, cx| ui.open_medal_batch(window, cx)),
                            ),
                    ),
                )
                .child(self.medal_panel.clone()),
            Page::Tools => self.tools_view(p, window, cx),
        };
        if self.page == Page::Dashboard && self.expanded_panel.is_some() {
            return root.child(self.page_body(body, p, cx)).into_any_element();
        }
        // 虚拟列表自行管理滚动，只有普通表单需要外层滚动视口。
        let scroll = match self.page {
            Page::Settings => Some(&self.settings_scroll),
            Page::Account => Some(&self.account_scroll),
            Page::Tools if !matches!(self.tools_tab, 2 | 7 | 8) => Some(&self.tools_scroll),
            _ => None,
        };
        let page_content = div()
            .id(("page-scroll", self.page as usize))
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px_5()
            .pb_4()
            .when(scroll.is_none(), |div| div.overflow_hidden())
            .when_some(scroll, |div, scroll| {
                // 右边距由正文和滚动条视口共同提供，与非滚动页面的 px_5 对齐。
                div.pr_2().overflow_y_scroll().track_scroll(scroll)
            })
            .child(body.when(scroll.is_some(), |div| div.flex_shrink_0()));
        let page_content = if let Some(scroll) = scroll {
            crate::ui_scroll::page_viewport(
                ("page-viewport", self.page as usize),
                ("page-scrollbar", self.page as usize),
                scroll,
                page_content,
            )
            .child(
                crate::ui_scroll::viewport_corners(Some(p.bg))
                    .left_5()
                    .right_5(),
            )
            .into_any_element()
        } else {
            page_content.into_any_element()
        };
        root.child(
            row()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .gap_0()
                .when(!self.in_standby(), |body| {
                    body.child(self.sidebar(p, short, room_count, cx))
                })
                .child(
                    col()
                        .flex_1()
                        .h_full()
                        .min_h_0()
                        .overflow_hidden()
                        .min_w_0()
                        .gap_0()
                        .child(
                            div()
                                .px_5()
                                .py(if short { px(8.) } else { px(16.) })
                                .flex_shrink_0()
                                .child(self.header(p, self.content_width(window) < 640., cx)),
                        )
                        .when(
                            self.health.expired
                                && !(self.page == Page::Account
                                    && self.account_tab == AccountTab::Login),
                            |d| {
                                d.child(
                                    row()
                                        .mx_5()
                                        .mb_2()
                                        .px_3()
                                        .py_1()
                                        .flex_shrink_0()
                                        .rounded_lg()
                                        .bg(p.wash(p.amber))
                                        .text_color(p.amber)
                                        .text_sm()
                                        .child(icon(IconName::CircleAlert))
                                        .child(text("Cookie 已过期或登录已失效"))
                                        .child(
                                            Button::new("renew-login")
                                                .small()
                                                .label("重新登录")
                                                .on_click(cx.listener(|ui, _, window, cx| {
                                                    ui.select_account_tab(
                                                        AccountTab::Login,
                                                        window,
                                                        cx,
                                                    );
                                                    ui.navigate(Page::Account, window, cx);
                                                })),
                                        ),
                                )
                            },
                        )
                        .when(self.preview && !short, |div| {
                            div.child(
                                row()
                                    .mx_5()
                                    .mb_2()
                                    .flex_shrink_0()
                                    .px_4()
                                    .py_2()
                                    .rounded_lg()
                                    .bg(p.tint)
                                    .text_sm()
                                    .text_color(p.accent)
                                    .child(icon(IconName::FlaskConical))
                                    .child(text(
                                        "示例预览 · 模拟房间与记录，账号、监控和外部操作已禁用",
                                    )),
                            )
                        })
                        .when(
                            matches!(
                                self.page,
                                Page::Pending | Page::Active | Page::Ended | Page::History
                            ),
                            |d| d.child(self.record_toolbar(p, cx)),
                        )
                        .when(self.page == Page::Settings, |d| {
                            d.child(self.settings_tabs(p, cx))
                        })
                        .when(self.page == Page::Account, |d| {
                            d.child(self.account_tabs(p, cx))
                        })
                        .when(self.page == Page::Tools && !self.in_standby(), |d| {
                            d.child(self.tools_tabs(p, cx))
                        })
                        .child(self.page_body(page_content, p, cx)),
                ),
        )
        .into_any_element()
    }
}

struct HistoryToolbar {
    edited: bool,
    status: String,
    page: String,
    previous: Option<usize>,
    next: Option<usize>,
}

impl HistoryToolbar {
    fn new(
        query: &crate::database::Query,
        result: &crate::database::History,
        draft: &str,
        busy: bool,
        failed: bool,
    ) -> Self {
        let edited = draft.trim() != query.search;
        let status = if failed {
            if edited {
                "查询失败，按回车查询新关键词"
            } else {
                "查询失败，请点击「查询」重试"
            }
            .to_owned()
        } else if busy {
            if edited {
                "正在查询，按回车应用新关键词"
            } else {
                "正在查询…"
            }
            .to_owned()
        } else if edited {
            let applied = if query.search.is_empty() {
                "未筛选关键词".to_owned()
            } else {
                format!(
                    "关键词「{}」",
                    crate::lottery_info::bounded(&query.search, 24)
                )
            };
            format!("关键词未应用，按回车查询 · 当前{applied}")
        } else {
            let scope = if query.filtered() { "匹配" } else { "共" };
            let value = crate::lottery_info::battery_value(result.battery);
            let income = if result.legacy_battery_count > 0 {
                format!(
                    "估计所得 {value}（{} 条旧记录按文案折算，单位未核实）",
                    result.legacy_battery_count
                )
            } else {
                format!("已知所得 {value}")
            };
            format!("{scope} {} 条 · 中奖 {} 次 · {income} · 未中 {} · 已参与待结果 {} · 待确认 {} · 结果未知 {}",
                result.total, result.wins, result.losses, result.joined, result.uncertain, result.unknown)
        };
        // 后台刷新期间可能仍保留旧结果，越界请求也可能被调到末页。查询成功后按返回页码和总数一起计算。
        let pages = history_pages(result.total, query.limit);
        let ready = !busy && !failed && result.page < pages;
        let page = if ready {
            format!("{} / {pages}", result.page + 1)
        } else {
            "—".to_owned()
        };
        // 输入新关键词时仍可看到上次查询的页码，但要先提交或撤销草稿才能翻页。
        let can_turn = ready && !edited;
        Self {
            edited,
            status,
            page,
            previous: (can_turn && result.page > 0).then(|| result.page - 1),
            next: (can_turn && result.page + 1 < pages).then(|| result.page + 1),
        }
    }
}

#[cfg(test)]
mod history_toolbar_tests {
    use super::HistoryToolbar;
    use crate::database::{History, Query};

    #[test]
    fn pending_failed_and_empty_queries_have_no_page_numbers_or_actions() {
        let query = Query {
            page: 2,
            limit: 20,
            ..Default::default()
        };
        let previous = History {
            total: 80,
            page: 2,
            ..Default::default()
        };
        let empty = History::default();
        for (result, busy, failed) in [
            (&empty, true, false),
            (&previous, true, false),
            (&previous, false, true),
            (&empty, false, false),
        ] {
            let toolbar = HistoryToolbar::new(&query, result, "", busy, failed);
            assert_eq!(toolbar.page, "—");
            assert_eq!((toolbar.previous, toolbar.next), (None, None));
        }
    }

    #[test]
    fn paging_uses_the_returned_page_and_stops_at_both_ends() {
        let query = Query {
            page: 99,
            limit: 20,
            ..Default::default()
        };
        for (page, label, previous, next) in [
            (0, "1 / 3", None, Some(1)),
            (1, "2 / 3", Some(0), Some(2)),
            (2, "3 / 3", Some(1), None),
        ] {
            let result = History {
                total: 41,
                page,
                ..Default::default()
            };
            let toolbar = HistoryToolbar::new(&query, &result, "", false, false);
            assert_eq!(toolbar.page, label);
            assert_eq!((toolbar.previous, toolbar.next), (previous, next));
        }
    }

    #[test]
    fn draft_blocks_old_query_paging_until_applied_or_reverted() {
        let query = Query {
            search: "红包".into(),
            limit: 20,
            ..Default::default()
        };
        let result = History {
            total: 50,
            page: 1,
            legacy_battery_count: 1,
            ..Default::default()
        };
        let draft = HistoryToolbar::new(&query, &result, "奖品", false, false);
        assert!(draft.edited && draft.status.contains("未应用") && draft.status.contains("红包"));
        assert_eq!((draft.previous, draft.next), (None, None));
        let reverted = HistoryToolbar::new(&query, &result, " 红包　", false, false);
        assert!(!reverted.edited && reverted.status.contains("匹配 50 条"));
        assert!(reverted.status.contains("估计所得") && reverted.status.contains("单位未核实"));
        assert_eq!((reverted.previous, reverted.next), (Some(0), Some(2)));
    }

    #[test]
    fn page_bounds_match_the_database_even_for_invalid_limits() {
        assert_eq!(super::history_pages(0, 0), 0);
        assert_eq!(super::history_pages(2, 0), 2);
        assert_eq!(super::history_pages(1001, usize::MAX), 2);
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn room_snapshot_preserves_alias_priority_with_unsorted_configuration() {
    let room = |source, id, anchor| crate::model::RoomSnapshot {
        source,
        id,
        anchor,
        ..Default::default()
    };
    let rooms = [
        room(70, 300, 8),
        room(20, 400, 9),
        room(10, 300, 9),
        room(40, 300, 9),
        room(30, 500, 9),
    ];
    let select = |anchor, configured: &[u64]| {
        current_room_snapshot(&room(30, 300, anchor), &rooms, configured).map(|row| row.source)
    };
    assert_eq!(select(9, &[40, 30, 10, 20, 70]), Some(30));
    assert_eq!(select(9, &[40, 10, 70, 20]), Some(10));
    assert_eq!(select(9, &[70]), None);
    assert_eq!(select(0, &[40, 30, 10]), Some(30));
    assert_eq!(select(0, &[40, 10]), None);
}

#[cfg(test)]
mod room_column_tests {
    use super::RoomColumns;

    #[test]
    fn title_and_time_keep_separate_columns_at_supported_widths() {
        // 960px 最小窗口 + 18px 最大字号 + 展开侧栏时的可用宽度（rem）。
        let minimum: f32 = (960. - 188.) / 18. - 2.5;
        assert!((minimum - 40.39).abs() < 0.05, "{minimum}");
        let compact = RoomColumns::for_available(minimum, false);
        assert!(
            compact.title_width(minimum) >= 4.,
            "最小宽度下标题列 {}rem 不可读",
            compact.title_width(minimum)
        );
        assert!(!compact.toolbar_labels);
        assert_eq!(compact.row_height, 3.);
        // 48rem 起使用完整列宽并恢复顶部栏文字标签。
        let regular = RoomColumns::for_available(48., false);
        assert!(
            regular.toolbar_labels && regular.time > compact.time && regular.host > compact.host
        );
        assert!(
            regular.title_width(48.) >= 6.5,
            "{}",
            regular.title_width(48.)
        );
        // 约 51rem 可用宽度（常见 1280 逻辑像素窗口 + 18px 字号）标题列保持约 9.5rem。
        assert!(RoomColumns::for_available(51., false).title_width(51.) >= 9.);
        assert_eq!(RoomColumns::for_available(60., true).row_height, 2.5);
        // 紧凑布局只压缩行高，不把标题和开播时间并回同一格。
        assert_eq!(RoomColumns::for_available(minimum, true).time, compact.time);
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn display_tabs_cover_all_interface_settings_once() {
    let indices = settings::group_indices("界面");
    let mut covered = Vec::new();
    for (section, label) in DisplaySection::TABS {
        let fields: Vec<_> = indices
            .iter()
            .copied()
            .filter(|&i| DisplaySection::for_key(settings::SETTINGS[i].key) == section)
            .collect();
        assert!(
            !fields.is_empty() && fields.len() <= 6,
            "{label}: {fields:?}"
        );
        covered.extend(fields);
    }
    covered.sort_unstable();
    assert_eq!(covered, indices);
}

#[cfg(test)]
mod notice_navigation_tests {
    use super::{feedback_action, resolve_record_notice, RECORD_MISSING_MESSAGE};
    use crate::ledger::{Record, MONITOR_ONLY};
    use crate::lottery_display::{PendingFilter, RecordPage};
    use crate::notification::{RecordId, Target};

    fn record(uid: u64, room: u64, kind: &str, id: u64, status: &str, end: u64) -> Record {
        Record {
            uid,
            room,
            kind: kind.into(),
            id,
            title: "测试抽奖".into(),
            status: status.into(),
            detail: String::new(),
            end,
            updated: 1,
            info: Default::default(),
        }
    }

    #[test]
    fn record_notice_uses_complete_key_and_click_time_status() {
        let mut row = record(7, 42, "red", 100, "found", 1_000);
        let other_packet = Record {
            id: 101,
            ..row.clone()
        };
        let other_kind = Record {
            kind: "anchor".into(),
            ..row.clone()
        };
        let other_uid = Record {
            uid: 8,
            ..row.clone()
        };
        let mut rows = vec![
            other_packet.clone(),
            other_kind.clone(),
            other_uid.clone(),
            row.clone(),
        ];
        let key = RecordId::new(&row);
        assert_ne!(key, RecordId::new(&other_packet));
        assert_ne!(key, RecordId::new(&other_kind));
        assert_ne!(key, RecordId::new(&other_uid));
        assert_eq!(key.find(&rows), Some(&row));
        assert_eq!(
            RecordId::new(&other_packet).find(&rows),
            Some(&other_packet)
        );

        let (found, page, filter) = resolve_record_notice(key, &rows, 100, PendingFilter::Skipped);
        assert_eq!(found, Some(row.clone()));
        assert_eq!(page, RecordPage::Pending(PendingFilter::Unjoined));
        assert_eq!(filter, PendingFilter::All, "跨筛选时改为全部以确保目标可见");

        row.status = "joined".into();
        rows[3] = row.clone();
        let (_, page, filter) = resolve_record_notice(key, &rows, 100, PendingFilter::Skipped);
        assert_eq!(page, RecordPage::Active);
        assert_eq!(filter, PendingFilter::Skipped);

        row.end = 100;
        rows[3] = row.clone();
        let (_, page, filter) = resolve_record_notice(key, &rows, 100, PendingFilter::Unjoined);
        assert_eq!(page, RecordPage::Ended);
        assert_eq!(filter, PendingFilter::Unjoined);
    }

    #[test]
    fn pending_filter_conflicts_show_the_target_and_matching_filters_are_kept() {
        let found = record(7, 42, "anchor", 1, "found", 500);
        let key = RecordId::new(&found);
        for (current, expected) in [
            (PendingFilter::All, PendingFilter::All),
            (PendingFilter::Unjoined, PendingFilter::Unjoined),
            (PendingFilter::Skipped, PendingFilter::All),
        ] {
            let (_, page, filter) = resolve_record_notice(key, &[found.clone()], 100, current);
            assert_eq!(page, RecordPage::Pending(PendingFilter::Unjoined));
            assert_eq!(filter, expected);
        }

        let skipped = Record {
            status: "skipped".into(),
            detail: "不满足参与条件".into(),
            ..found.clone()
        };
        let key = RecordId::new(&skipped);
        for (current, expected) in [
            (PendingFilter::All, PendingFilter::All),
            (PendingFilter::Skipped, PendingFilter::Skipped),
            (PendingFilter::Unjoined, PendingFilter::All),
        ] {
            let (_, page, filter) = resolve_record_notice(key, &[skipped.clone()], 100, current);
            assert_eq!(page, RecordPage::Pending(PendingFilter::Skipped));
            assert_eq!(filter, expected);
        }
        let monitor_only = Record {
            detail: MONITOR_ONLY.into(),
            ..skipped.clone()
        };
        let (_, page, filter) = resolve_record_notice(
            RecordId::new(&monitor_only),
            &[monitor_only],
            100,
            PendingFilter::Skipped,
        );
        assert_eq!(page, RecordPage::Pending(PendingFilter::Unjoined));
        assert_eq!(filter, PendingFilter::All);
    }

    #[test]
    fn missing_record_falls_back_to_all_records_with_a_notice() {
        let existing = record(7, 42, "red", 100, "found", 500);
        let missing = RecordId {
            id: 999,
            ..RecordId::new(&existing)
        };
        let (row, page, filter) =
            resolve_record_notice(missing, &[existing], 100, PendingFilter::Skipped);
        assert_eq!(row, None);
        assert_eq!(page, RecordPage::History);
        assert_eq!(filter, PendingFilter::Skipped);
        assert!(
            RECORD_MISSING_MESSAGE.contains("找不到")
                && RECORD_MISSING_MESSAGE.contains("全部记录")
        );
    }

    #[test]
    fn feedback_actions_share_notice_labels_for_every_target() {
        let key = RecordId {
            uid: 7,
            room: 42,
            red: true,
            id: 100,
        };
        for (target, label) in [
            (Target::Room(42), "打开直播间"),
            (Target::Record(key), "查看记录"),
            (Target::Log(9), "定位对应日志"),
            (Target::Settings, "打开通知设置"),
            (Target::Account, "打开账号与数据"),
            (Target::Medals, "查看勋章任务"),
        ] {
            assert_eq!(super::inbox::notice_action_label(target), label);
            assert_eq!(feedback_action(Some(target)), label);
        }
        assert_eq!(feedback_action(None), "全屏查看运行动态");
    }
}
