//! 只使用当前账号的勋章墙和本地房间快照，不补发网络请求。
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Add,
    Existing,
    Invalid,
    Duplicate,
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    anchor: u64,
    requested: u64,
    source: u64,
    room: u64,
    state: State,
}

// 不让冲突房号由遍历顺序决定归属。配置短号与正式号都参与冲突检查。
fn classify(rows: &mut [Entry], configured: &[u64]) {
    let mut owners = BTreeMap::new();
    let mut rooms = BTreeMap::new();
    for item in rows.iter() {
        if item.anchor == 0 {
            continue;
        }
        for id in [item.requested, item.source, item.room]
            .into_iter()
            .filter(|id| *id != 0)
        {
            let owner = owners.entry(id).or_insert(item.anchor);
            if *owner != item.anchor {
                *owner = 0;
            }
        }
        if item.room != 0 {
            let room = rooms.entry(item.anchor).or_insert(item.room);
            if *room != item.room {
                *room = 0;
            }
        }
    }
    let mut seen = BTreeSet::new();
    for item in rows {
        item.state = if item.anchor == 0
            || item.room == 0
            || item.source == 0
            || rooms.get(&item.anchor) != Some(&item.room)
            || [item.requested, item.source, item.room]
                .iter()
                .any(|id| owners.get(id) == Some(&0))
        {
            State::Invalid
        } else if !seen.insert(item.anchor) {
            State::Duplicate
        } else if configured.contains(&item.source) {
            State::Existing
        } else {
            State::Add
        };
    }
}

#[derive(PartialEq, Eq)]
struct Preview {
    uid: u64,
    generation: u64,
    rows: Vec<Entry>,
}

#[derive(Clone, Copy)]
enum Action {
    Add,
    Live(bool),
    Red,
    Group,
}

fn extend_alerts(prefs: &mut Preferences, sources: &[u64]) {
    let rules = &mut prefs.red_alerts;
    if sources.is_empty() || (rules.enabled && rules.groups.is_empty() && rules.rooms.is_empty()) {
        return;
    }
    rules.rooms.extend_from_slice(sources);
    rules.rooms.sort_unstable();
    rules.rooms.dedup();
    rules.enabled = true;
}

impl LotteryApp {
    fn medal_batch_preview(&self, cx: &App) -> Result<Preview> {
        ensure!(
            !self.preview && !self.exiting && !self.restore_busy && self.page == Page::Medals,
            "当前无法管理勋章主播"
        );
        let api = self.account_client.api()?;
        let uid = api.local_medal_uid().unwrap_or(0);
        let panel = self.medal_panel.read(cx);
        ensure!(
            uid != 0 && !api.expired() && panel.link_revision().0 == uid,
            "账号已变化或登录过期，请刷新勋章墙"
        );
        let medals = panel.selected_medals();
        ensure!(!medals.is_empty(), "请先在勋章墙勾选主播");
        let (generation, snapshots) = {
            let shared = self.shared.lock().unwrap();
            (shared.account_generation, shared.rooms.clone())
        };
        let mut rows = Vec::with_capacity(medals.len());
        for medal in medals {
            let requested = medal.link_room();
            let recent = api.recent_room(medal.anchor, requested);
            let (source, room) = resolve_medal_room(&medal, recent, &self.config.rooms, &snapshots)
                .unwrap_or_default();
            rows.push(Entry {
                name: medal.name,
                anchor: medal.anchor,
                requested,
                source,
                room,
                state: State::Invalid,
            });
        }
        classify(&mut rows, &self.config.rooms);
        Ok(Preview {
            uid,
            generation,
            rows,
        })
    }

    fn apply_medal_batch(
        &mut self,
        preview: &Preview,
        action: Action,
        group: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String> {
        ensure!(
            !self.stopping && !self.dirty && !self.json_dirty,
            "请等待监控停止，并先应用或重置设置草稿"
        );
        ensure!(
            &self.medal_batch_preview(cx)? == preview,
            "账号、勾选或房间已变化，请关闭后重新预览"
        );
        let target = if matches!(action, Action::Add) {
            State::Add
        } else {
            State::Existing
        };
        let ids: Vec<_> = preview
            .rows
            .iter()
            .filter(|r| r.state == target)
            .map(|r| r.source)
            .collect();
        ensure!(!ids.is_empty(), "没有可操作的直播间");
        let count = ids.len();
        match action {
            Action::Add | Action::Live(_) => {
                let mut next = self.config.clone();
                let verb = match action {
                    Action::Add => {
                        next.rooms.extend(ids);
                        "已加入直播列表"
                    }
                    Action::Live(true) => {
                        next.live_notice_rooms.extend(ids);
                        next.live_notice_rooms.sort_unstable();
                        next.live_notice_rooms.dedup();
                        "已勾选开播提醒"
                    }
                    Action::Live(false) => {
                        next.live_notice_rooms.retain(|id| !ids.contains(id));
                        "已取消开播提醒"
                    }
                    _ => unreachable!(),
                };
                self.persist(next, window, cx)?;
                self.sync_json(window, cx);
                self.last_refresh = None;
                Ok(format!("{verb}：{count} 个直播间"))
            }
            Action::Group | Action::Red => {
                let mut next = self.ui_preferences.clone();
                let verb = if matches!(action, Action::Group) {
                    let group = group.trim();
                    ensure!(
                        !group.is_empty()
                            && group.chars().count() <= 16
                            && !group.contains(char::is_control),
                        "请输入 1–16 字的单行分组名称"
                    );
                    for id in ids {
                        next.room_labels.entry(id).or_default().group = group.to_owned();
                    }
                    "已更新分组"
                } else {
                    extend_alerts(&mut next, &ids);
                    "已开启定向红包提醒，覆盖所选"
                };
                next.save(&store::dir())?;
                self.ui_preferences = next;
                self.preference_write = Default::default();
                if matches!(action, Action::Group) {
                    if let Some(runner) = &self.runner {
                        runner.update_red_groups(&self.ui_preferences.room_labels);
                    }
                    self.room_rows_cache = None;
                    self.last_rooms_revision = None;
                    self.last_refresh = None;
                    self.prune_room_batch_selection();
                }
                self.shared
                    .lock()
                    .unwrap()
                    .notifications
                    .retain(|n| !n.is_red_alert());
                Ok(format!("{verb}：{count} 个直播间"))
            }
        }
    }

    pub(super) fn open_medal_batch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preview = match self.medal_batch_preview(cx) {
            Ok(value) => Rc::new(value),
            Err(err) => {
                self.report(Err(err), "", cx);
                return;
            }
        };
        let activity = self.activity.clone();
        let owner = cx.weak_entity();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("分组名称（1–16 字）"));
        let error = Rc::new(RefCell::new(String::new()));
        let scroll = ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let count = |state| preview.rows.iter().filter(|row| row.state == state).count();
            let add = count(State::Add);
            let existing = count(State::Existing);
            let mut form = col().gap_2()
                .child(text(format!("全部勾选（含筛选外） · 可新增 {add} · 已监控 {existing} · 无效或冲突 {} · 重复 {}", count(State::Invalid), count(State::Duplicate))).text_sm())
                .child(text("加入仅处理新增房间。提醒与分组仅作用于已监控房间，分组会影响按组参与。开播提醒仍受全局设置控制。定向红包提醒替代普通红包发现提醒，保留已有范围。").text_sm())
                .child(Input::new(&input).aria_label("分组名称").cleanable(true));
            let mut actions = row().flex_wrap().gap_2();
            for (index,(label, action)) in [("加入直播列表",Action::Add),("勾选开播提醒",Action::Live(true)),("取消开播提醒",Action::Live(false)),("开启红包提醒",Action::Red),("应用分组",Action::Group)].into_iter().enumerate() {
                let owner = owner.clone();
                let snapshot = preview.clone();
                let input = input.clone();
                let error = error.clone();
                actions = actions.child(Button::new(("medal-batch-action",index)).small().label(label)
                    .disabled(if matches!(action, Action::Add) { add == 0 } else { existing == 0 })
                    .on_click(move |_,w,cx| {
                        let group = input.read(cx).value().to_string();
                        let _ = owner.update(cx,|ui,cx| match ui.apply_medal_batch(&snapshot, action, &group, w, cx) {
                            Ok(message) => { w.close_dialog(cx); ui.report(Ok(()), message, cx); }
                            Err(err) => { *error.borrow_mut() = format!("{err:#}"); w.refresh(); }
                        });
                    }));
            }
            form = form.child(actions).child(text("所选主播 · 点击进行中的本地活动查看记录（离开面板将丢弃分组输入）").text_sm());
            let mut number = 0usize;
            for item in &preview.rows {
                let status = match item.state {
                    State::Invalid => "无效或身份冲突，跳过".to_owned(),
                    State::Duplicate => "重复，跳过".to_owned(),
                    State::Existing => format!("已监控 #{} · 房间 {}", item.source,item.room),
                    State::Add => format!("可新增 #{}", item.source),
                };
                form = form.child(text(format!("{}（{}） · {status}", item.name, item.anchor)).text_sm());
                if !matches!(item.state, State::Add | State::Existing) { continue; }
                let Some(active) = activity.get(item.room) else { continue; };
                for &key in &active.active {
                    if key.uid != preview.uid { continue; }
                    number += 1;
                    let owner = owner.clone();
                    let snapshot = preview.clone();
                    let problem = error.clone();
                    let kind = if key.red { "红包" } else { "天选" };
                    form = form.child(Button::new(("medal-batch-record", number)).small().ghost().label(format!("{kind} #{} · 查看记录", key.id)).on_click(move |_, w, cx| {
                        let _ = owner.update(cx,|ui,cx| {
                            if ui.medal_batch_preview(cx).as_ref().ok() != Some(snapshot.as_ref()) {
                                *problem.borrow_mut() = "账号、勾选或房间已变化，请关闭后重新预览".into(); w.refresh(); return;
                            }
                            w.close_dialog(cx);
                            ui.activate_notice(crate::notification::Target::Record(key),w,cx);
                        });
                    }));
                }
            }
            if number == 0 { form = form.child(text("暂无进行中的活动记录").text_sm()); }
            dialog.title("勋章主播批量管理").width((window.viewport_size().width * 0.94).min(px(720.)))
                .child(dialog_scroll_area("medal-batch-scroll", &scroll, window.viewport_size().height * 0.56, form))
                .when(!error.borrow().is_empty(), |dialog| dialog.child(text(error.borrow().clone()).text_color(Palette::new(cx).danger)))
                .footer(row().justify_end().child(Button::new("medal-batch-close").label("关闭").on_click(|_,w,cx| w.close_dialog(cx))))
        });
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use super::*;
    #[test]
    fn batch_excludes_both_conflicting_owners_and_preserves_short_source() {
        let mut rows = [
            (1, 7, 88),
            (1, 7, 88),
            (2, 90, 90),
            (3, 90, 90),
            (4, 0, 0),
            (5, 91, 91),
        ]
        .map(|(anchor, source, room)| Entry {
            anchor,
            source,
            room,
            requested: room,
            name: String::new(),
            state: State::Invalid,
        });
        classify(&mut rows, &[7]);
        assert_eq!(
            rows.map(|r| r.state),
            [
                State::Existing,
                State::Duplicate,
                State::Invalid,
                State::Invalid,
                State::Invalid,
                State::Add
            ]
        );
    }
    #[test]
    fn batch_alerts_keep_all_rooms_or_extend_the_existing_subset() {
        let mut prefs = Preferences::default();
        extend_alerts(&mut prefs, &[]);
        assert!(!prefs.red_alerts.enabled);
        extend_alerts(&mut prefs, &[9, 7, 9]);
        assert!(prefs.red_alerts.enabled);
        assert_eq!(prefs.red_alerts.rooms, [7, 9]);
        prefs.red_alerts.rooms.clear();
        extend_alerts(&mut prefs, &[1]);
        assert!(prefs.red_alerts.rooms.is_empty());
        prefs.red_alerts.groups.push("已有".into());
        extend_alerts(&mut prefs, &[1]);
        assert_eq!(prefs.red_alerts.rooms, [1]);
        assert_eq!(prefs.red_alerts.groups, ["已有"]);
    }
}
