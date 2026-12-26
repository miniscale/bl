//! 房间标记只影响工作台显示。房间号始终取配置中的 source，避免短号解析后丢失标记。
use super::*;
use crate::room_filter::RoomRow;
use crate::ui_layout::{RoomGroup, RoomLabel};
use gpui_kit::component::checkbox::Checkbox;
use std::{cell::Cell, collections::BTreeSet};

// 输入行已通过状态/关键词筛选，这里再叠加分组并稳定置顶，不重新创建房间或替换快照下标。
// rows 必须对应传入的同一份 rooms 快照；后续按 index 读取名称及执行原始 source 操作。
fn group_rows(mut rows: Vec<RoomRow>, rooms: &[RoomSnapshot], prefs: &Preferences) -> Vec<RoomRow> {
    if prefs.room_group.is_some() {
        rows.retain(|row| prefs.matches_group(rooms[row.index].source));
    }
    if !prefs.room_labels.is_empty() {
        // 稳定排序，不改变同为置顶或普通房间的相对顺序。
        rows.sort_by_key(|row| {
            !prefs
                .room_labels
                .get(&rooms[row.index].source)
                .is_some_and(|label| label.pinned)
        });
    }
    rows
}

// 只汇总当前配置仍在监控的房间，历史保留的标签不会单独生成菜单项；集合负责去重和排序。
fn group_names(ids: &[u64], prefs: &Preferences) -> BTreeSet<String> {
    ids.iter()
        .filter_map(|id| prefs.room_labels.get(id))
        .filter(|label| !label.group.is_empty())
        .map(|label| label.group.clone())
        .collect()
}

fn group_name(group: Option<&RoomGroup>) -> &str {
    match group {
        None => "全部分组",
        Some(RoomGroup::Pinned) => "仅置顶",
        Some(RoomGroup::Ungrouped) => "未分组",
        Some(RoomGroup::Named(name)) => name,
    }
}

fn existing_groups(names: Rc<BTreeSet<String>>, input: Entity<InputState>) -> impl IntoElement {
    Button::new("existing-room-groups")
        .label("已有分组")
        .dropdown_caret(true)
        .dropdown_menu(move |mut menu, _, _| {
            for name in names.iter() {
                let input = input.clone();
                let name = name.clone();
                menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                    move |_, window, cx| {
                        input.update(cx, |state, cx| state.set_value(name.clone(), window, cx));
                    },
                ));
            }
            menu.scrollable(true).accessibility_label("选择已有分组")
        })
}

// 先完成单行与字符数校验再改偏好，错误不会留下半份修改；全部清空且不置顶时移除冗余条目。
// 返回该房间是否进出当前分组筛选范围，单改备注无需重算侧栏数量。
fn set_label(
    prefs: &mut Preferences,
    room: u64,
    group: &str,
    note: &str,
    pinned: bool,
) -> Result<bool> {
    let group = group.trim();
    let note = note.trim();
    ensure!(group.chars().count() <= 16, "分组名称最多 16 个字");
    ensure!(note.chars().count() <= 80, "备注最多 80 个字");
    ensure!(
        !group.contains(char::is_control) && !note.contains(char::is_control),
        "分组和备注请使用单行文字"
    );
    let matched = prefs.matches_group(room);
    if group.is_empty() && note.is_empty() && !pinned {
        prefs.room_labels.remove(&room);
    } else {
        prefs.room_labels.insert(
            room,
            RoomLabel {
                group: group.into(),
                note: note.into(),
                pinned,
            },
        );
    }
    Ok(matched != prefs.matches_group(room))
}

impl LotteryApp {
    pub(in crate::ui) fn grouped_room_rows(&self, rows: Vec<RoomRow>) -> Vec<RoomRow> {
        group_rows(rows, &self.rooms, &self.ui_preferences)
    }

    pub(super) fn room_group_title(&self, room: u64, title: &str) -> String {
        let Some(label) = self.ui_preferences.room_labels.get(&room) else {
            return title.to_owned();
        };
        let mut parts = Vec::new();
        if label.pinned {
            parts.push("置顶");
        }
        if !label.group.is_empty() {
            parts.push(label.group.as_str());
        }
        if !label.note.is_empty() {
            parts.push(label.note.as_str());
        }
        parts.push(title);
        parts.join(" · ")
    }

    // 内置筛选以枚举区分，用户分组以 Named 保存，所以同名的“未分组”也不会冒充内置条件。
    // 打开菜单时读取最新分组名，选择后统一标记偏好待保存并将列表移回顶部。
    pub(super) fn room_group_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        let selected = self.ui_preferences.room_group.clone();
        let name = group_name(selected.as_ref());
        let mut short: String = name.chars().take(4).collect();
        if short != name {
            short.push('…');
        }
        Button::new("room-group-filter")
            .small()
            .label(short)
            .accessibility_label(format!("按分组筛选，当前{name}"))
            .tooltip(format!(
                "当前：{name}。使用房间行的编辑按钮设置分组、备注和置顶。"
            ))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, cx| {
                let Some(app) = owner.upgrade() else {
                    return menu;
                };
                let ui = app.read(cx);
                let names = group_names(&ui.config.rooms, &ui.ui_preferences);
                let choices = [None, Some(RoomGroup::Pinned), Some(RoomGroup::Ungrouped)];
                for choice in choices
                    .into_iter()
                    .chain(names.into_iter().map(|s| Some(RoomGroup::Named(s))))
                {
                    let owner = owner.clone();
                    let label = match &choice {
                        Some(RoomGroup::Named(s)) => format!("分组 · {s}"),
                        other => group_name(other.as_ref()).to_owned(),
                    };
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(choice == selected)
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |ui, cx| {
                                    ui.ui_preferences.room_group = choice.clone();
                                    ui.room_filter_changed(cx);
                                });
                            }),
                    );
                }
                menu.scrollable(true).accessibility_label("按房间分组筛选")
            })
    }

    pub(super) fn room_group_button(&self, room: u64, p: Palette, cx: &Context<Self>) -> Button {
        let pinned = self
            .ui_preferences
            .room_labels
            .get(&room)
            .is_some_and(|label| label.pinned);
        Button::new(("room-group-edit", room))
            .ghost()
            .small()
            .icon(if pinned {
                IconName::Pin
            } else {
                IconName::Pencil
            })
            .when(pinned, |b| b.bg(p.tint).text_color(p.accent))
            .accessibility_label(format!("编辑房间 {room} 的分组、备注和置顶"))
            .tooltip("编辑分组、备注和置顶")
            .disabled(self.exiting)
            .on_click(cx.listener(move |ui, _, window, cx| ui.edit_room_label(room, window, cx)))
    }

    // 弹窗输入和置顶开关都是局部草稿，取消无需回滚主状态；保存错误留在弹窗内供修改重试。
    pub(super) fn edit_room_label(&self, room: u64, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let label = self
            .ui_preferences
            .room_labels
            .get(&room)
            .cloned()
            .unwrap_or_default();
        let names = Rc::new(group_names(&self.config.rooms, &self.ui_preferences));
        let group = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入新分组，留空则不分组")
                .default_value(label.group)
        });
        let note = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("仅保存在本机")
                .default_value(label.note)
        });
        let pinned = Rc::new(Cell::new(label.pinned));
        let error = Rc::new(RefCell::new(String::new()));
        window.open_dialog(cx, move |dialog, window, cx| {
            let p = Palette::new(cx);
            let owner = owner.clone();
            let group = group.clone();
            let note = note.clone();
            let pinned = pinned.clone();
            let toggle = pinned.clone();
            let error = error.clone();
            let message = error.borrow().clone();
            let save = Button::new("save-room-label")
                .primary()
                .label("保存")
                .on_click({
                    let group = group.clone();
                    let note = note.clone();
                    let pinned = pinned.clone();
                    move |_, w, cx| {
                        let _ = owner.update(cx, |ui, cx| {
                            let result = ui.save_room_label(
                                room,
                                &group.read(cx).value(),
                                &note.read(cx).value(),
                                pinned.get(),
                            );
                            if let Err(err) = result {
                                *error.borrow_mut() = format!("{err:#}");
                                w.refresh();
                                return;
                            }
                            w.close_dialog(cx);
                            let message = if !ui.ui_preferences.matches_group(room) {
                                "已更新，房间不在当前筛选范围内"
                            } else {
                                "已更新房间分组、备注和置顶"
                            };
                            ui.report(Ok(()), message, cx);
                        });
                    }
                });
            dialog
                .title(format!("编辑直播间 #{room}"))
                .width((window.viewport_size().width * 0.9).min(px(460.)))
                .child(text("分组（最多 16 字）").text_sm())
                .child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&group).aria_label("房间分组").cleanable(true)),
                        )
                        .when(!names.is_empty(), |r| {
                            r.child(existing_groups(names.clone(), group.clone()))
                        }),
                )
                .child(text("备注（最多 80 字）").text_sm())
                .child(Input::new(&note).aria_label("房间备注").cleanable(true))
                .child(
                    Checkbox::new("pin-room")
                        .label("在直播间列表中置顶")
                        .checked(pinned.get())
                        .on_change(move |value, window, _| {
                            toggle.set(*value);
                            window.refresh();
                        }),
                )
                .when(!message.is_empty(), |d| {
                    d.child(text(message).text_sm().text_color(p.danger))
                })
                .footer(
                    row()
                        .justify_end()
                        .child(
                            Button::new("cancel-room-label")
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(save),
                )
        });
    }

    // 再次确认房间仍在配置中；正式模式先保存 next，再替换内存，落盘失败保留旧标记与输入草稿。
    // 预览只改内存。新置顶时回到列表顶部，房间仍须满足当前筛选条件。编辑已置顶房间的备注会保留阅读位置。
    pub(crate) fn save_room_label(
        &mut self,
        room: u64,
        group: &str,
        note: &str,
        pinned: bool,
    ) -> Result<()> {
        ensure!(self.config.rooms.contains(&room), "房间已移除");
        let mut next = self.ui_preferences.clone();
        let group_match_changed = set_label(&mut next, room, group, note, pinned)?;
        if !self.preview {
            next.save(&store::dir())?;
        }
        if pinned
            && !self
                .ui_preferences
                .room_labels
                .get(&room)
                .is_some_and(|label| label.pinned)
        {
            self.room_scroll
                .scroll_to_item_strict(0, ScrollStrategy::Top);
        }
        self.ui_preferences = next;
        if let Some(runner) = &self.runner {
            runner.update_red_groups(&self.ui_preferences.room_labels);
        }
        self.room_rows_cache = None;
        if group_match_changed && self.page != Page::Dashboard {
            // 本地标记不会改变监控快照版本，勋章页也要让下一次刷新重算侧栏。
            self.last_rooms_revision = None;
            self.last_refresh = None;
        }
        self.prune_room_batch_selection();
        self.preference_write = Default::default();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        group_names, group_rows, set_label, BTreeSet, Preferences, RoomGroup, RoomSnapshot,
    };
    use crate::room_filter::Live;

    #[test]
    fn label_edits_signal_paused_sidebar_group_changes() {
        let mut prefs = Preferences {
            room_group: Some(RoomGroup::Pinned),
            ..Default::default()
        };
        prefs.room_filter.connection = Some(crate::room_filter::Connection::Paused);
        let count = |prefs: &Preferences| {
            let ids = [12, 24].into_iter().filter(|&id| prefs.matches_group(id));
            prefs.room_filter.count_configured(ids, &[], false, "")
        };
        assert_eq!(count(&prefs), 0);
        assert!(set_label(&mut prefs, 12, "常看", "", true).unwrap());
        assert_eq!(count(&prefs), 1);
        assert!(!set_label(&mut prefs, 12, "常看", "备注", true).unwrap());
        assert!(set_label(&mut prefs, 12, "常看", "", false).unwrap());
        assert_eq!(count(&prefs), 0);
        prefs.room_group = Some(RoomGroup::Named("常看".into()));
        assert_eq!(count(&prefs), 1);
        assert!(set_label(&mut prefs, 12, "", "", false).unwrap());
        assert_eq!(count(&prefs), 0);
    }

    #[test]
    fn grouping_preserves_snapshot_identity_and_existing_filters() {
        let rooms = [12, 24, 36, 48, 60].map(|source| RoomSnapshot {
            source,
            id: source + 1000,
            live: Some(if source == 48 { 0 } else { 1 }),
            name: if source == 60 { "其他" } else { "主播" }.into(),
            ..Default::default()
        });
        let mut prefs = Preferences::default();
        set_label(&mut prefs, 24, "常看", "", true).unwrap();
        set_label(&mut prefs, 36, "常看", "", false).unwrap();
        set_label(&mut prefs, 48, "常看", "", true).unwrap();
        set_label(&mut prefs, 60, "常看", "", false).unwrap();
        let visible = |prefs: &Preferences| {
            let rows = prefs.room_filter.rows(&rooms, true, &prefs.room_search);
            group_rows(rows, &rooms, prefs)
                .into_iter()
                .map(|row| rooms[row.index].source)
                .collect::<Vec<_>>()
        };
        assert_eq!(visible(&prefs), [24, 48, 12, 36, 60]);
        prefs.room_group = Some(RoomGroup::Pinned);
        assert_eq!(visible(&prefs), [24, 48]);
        prefs.room_group = Some(RoomGroup::Named("常看".into()));
        prefs.room_filter.live = Some(Live::Streaming);
        prefs.room_search = "主播".into();
        assert_eq!(visible(&prefs), [24, 36]);
        prefs.room_group = Some(RoomGroup::Ungrouped);
        assert_eq!(visible(&prefs), [12]);
    }

    #[test]
    fn custom_names_do_not_conflict_with_builtin_choices_or_removed_rooms() {
        let mut prefs = Preferences::default();
        set_label(&mut prefs, 1, " 未分组 ", " 备注 ", false).unwrap();
        set_label(&mut prefs, 2, "未分组", "", false).unwrap();
        set_label(&mut prefs, 3, "仅置顶", "", true).unwrap();
        set_label(&mut prefs, 4, "", "备注", true).unwrap();
        assert_eq!(prefs.room_labels[&1].note, "备注");
        assert_eq!(
            group_names(&[1, 2, 4], &prefs),
            BTreeSet::from(["未分组".to_owned()])
        );
        prefs.room_group = Some(RoomGroup::Named("未分组".into()));
        assert!(prefs.matches_group(1));
        assert!(!prefs.matches_group(4));
        prefs.room_group = Some(RoomGroup::Ungrouped);
        assert!(!prefs.matches_group(1));
        assert!(prefs.matches_group(4));
        set_label(&mut prefs, 1, " ", "", false).unwrap();
        assert!(!prefs.room_labels.contains_key(&1));
        assert!(prefs.matches_group(1));
    }

    #[test]
    fn invalid_edits_leave_the_previous_label_intact() {
        let mut prefs = Preferences::default();
        set_label(&mut prefs, 2, &"组".repeat(16), &"字".repeat(80), true).unwrap();
        let saved = prefs.clone();
        assert!(set_label(&mut prefs, 2, &"组".repeat(17), "", false).is_err());
        assert!(set_label(&mut prefs, 2, "", &"字".repeat(81), false).is_err());
        assert!(set_label(&mut prefs, 2, "", "首行\n次行", false).is_err());
        assert_eq!(prefs, saved);
    }
}
