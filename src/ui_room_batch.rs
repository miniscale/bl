//! 工作台房间的批量选择与批量操作。
use super::view::{row, text};
use super::*;
use std::collections::BTreeSet;

// 快照按已排序的配置同步，置顶只调整展示下标。保存配置后可能暂缺新增行，
// 因此分别核对配置与快照，不能直接用配置下标读取快照。
fn batch_matcher<'a>(
    configured: &'a [u64],
    rooms: &'a [RoomSnapshot],
    prefs: &'a Preferences,
    running: bool,
) -> impl Fn(&u64) -> bool + 'a {
    let matches = prefs.room_filter.matcher(running, &prefs.room_search);
    move |&id| {
        configured.binary_search(&id).is_ok()
            && prefs.matches_group(id)
            && rooms
                .binary_search_by_key(&id, |room| room.source)
                .is_ok_and(|i| matches((i, &rooms[i])).is_some())
    }
}

impl LotteryApp {
    fn batch_visible(&self) -> impl Fn(&u64) -> bool + '_ {
        batch_matcher(
            &self.config.rooms,
            &self.rooms,
            &self.ui_preferences,
            self.runner.is_some() || self.preview,
        )
    }

    fn checked_room_batch_selection(&self) -> Result<BTreeSet<u64>> {
        ensure!(!self.stopping && !self.exiting, "正在停止监控，请稍候");
        ensure!(!self.json_dirty, "请先应用或重置高级 JSON");
        let selected = self.room_batch_selection.clone();
        ensure!(!selected.is_empty(), "请先选择至少一个直播间");
        ensure!(
            selected.iter().all(self.batch_visible()),
            "所选房间已不在当前筛选结果中，请重新选择"
        );
        Ok(selected)
    }

    /// 房间快照、监控运行状态或配置变化后，只保留当前筛选结果中仍然可见的房间。
    pub(super) fn prune_room_batch_selection(&mut self) -> bool {
        if !self.room_batch_mode || self.room_batch_selection.is_empty() {
            return false;
        }
        let visible = batch_matcher(
            &self.config.rooms,
            &self.rooms,
            &self.ui_preferences,
            self.runner.is_some() || self.preview,
        );
        let before = self.room_batch_selection.len();
        self.room_batch_selection.retain(visible);
        before != self.room_batch_selection.len()
    }

    pub(super) fn toggle_room_batch(&mut self, cx: &mut Context<Self>) {
        self.room_batch_mode = !self.room_batch_mode;
        self.room_batch_selection.clear();
        cx.notify();
    }

    pub(super) fn toggle_room_batch_selection(
        &mut self,
        id: u64,
        checked: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.room_batch_mode
            || self.stopping
            || self.exiting
            || self.json_dirty
            || !self.batch_visible()(&id)
        {
            return;
        }
        if checked {
            self.room_batch_selection.insert(id);
        } else {
            self.room_batch_selection.remove(&id);
        }
        cx.notify();
    }

    pub(super) fn set_room_batch_all(
        &mut self,
        ids: &[u64],
        checked: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.room_batch_mode || self.stopping || self.exiting || self.json_dirty {
            return;
        }
        let visible = batch_matcher(
            &self.config.rooms,
            &self.rooms,
            &self.ui_preferences,
            self.runner.is_some() || self.preview,
        );
        let applicable = ids.iter().copied().filter(visible);
        if checked {
            self.room_batch_selection.extend(applicable);
        } else {
            for id in applicable {
                self.room_batch_selection.remove(&id);
            }
        }
        cx.notify();
    }

    pub(super) fn batch_update_room_notice(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = (|| -> Result<()> {
            let selected = self.checked_room_batch_selection()?;
            let mut next = self.config.clone();
            next.live_notice_rooms.retain(|id| !selected.contains(id));
            if enabled {
                next.live_notice_rooms.extend(selected.iter().copied());
            }
            next.live_notice_rooms.sort_unstable();
            next.live_notice_rooms.dedup();
            self.persist(next, window, cx)?;
            self.sync_json(window, cx);
            Ok(())
        })();
        let count = self.room_batch_selection.len();
        self.report(
            result,
            format!(
                "已{} {} 个直播间的开播提醒",
                if enabled { "开启" } else { "关闭" },
                count
            ),
            cx,
        );
    }

    pub(super) fn confirm_batch_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = match self.checked_room_batch_selection() {
            Ok(selected) => selected,
            Err(error) => {
                self.report(Err(error), "批量删除未执行", cx);
                return;
            }
        };
        let owner = cx.weak_entity();
        window.open_dialog(cx, move |dialog, window, _cx| {
            let selected = selected.clone();
            let owner = owner.clone();
            dialog
                .title("确认批量删除")
                .width((window.viewport_size().width * 0.9).min(px(520.)))
                .child(text(format!(
                    "将从监控配置中移除 {} 个直播间？此操作不会删除历史记录。",
                    selected.len()
                )))
                .footer(
                    row()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("batch-remove-cancel")
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("batch-remove-confirm")
                                .primary()
                                .label("确认删除")
                                .on_click(move |_, w, cx| {
                                    let selected = selected.clone();
                                    let _ = owner.update(cx, |ui, cx| {
                                        let result = (|| -> Result<()> {
                                            let current = ui.checked_room_batch_selection()?;
                                            ensure!(
                                                current == selected,
                                                "所选房间已变化，请关闭确认框后重新选择"
                                            );
                                            let mut next = ui.config.clone();
                                            next.rooms.retain(|id| !selected.contains(id));
                                            next.live_notice_rooms
                                                .retain(|id| !selected.contains(id));
                                            ui.persist(next, w, cx)?;
                                            ui.sync_json(w, cx);
                                            ui.room_batch_selection.clear();
                                            ui.room_batch_mode = false;
                                            ui.last_refresh = None;
                                            // persist 已按新配置清理房间快照并使房间 revision 失效。
                                            Ok(())
                                        })();
                                        if result.is_ok() {
                                            w.close_dialog(cx);
                                        }
                                        ui.report(
                                            result,
                                            format!("已删除 {} 个直播间", selected.len()),
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{batch_matcher, Preferences, RoomSnapshot};

    #[test]
    fn batch_visibility_checks_both_configuration_and_snapshot() {
        let rooms = [7, 42, 99].map(|source| RoomSnapshot {
            source,
            id: 42,
            live: Some(1),
            ..Default::default()
        });
        let configured = [7, 8, 99];
        let mut prefs = Preferences::default();
        let candidates = [7, 8, 42, 99];
        let selected = |prefs: &Preferences| {
            candidates
                .into_iter()
                .filter(batch_matcher(&configured, &rooms, prefs, true))
                .collect::<Vec<_>>()
        };
        assert_eq!(selected(&prefs), [7, 99]);
        prefs.room_search = "#99".into();
        assert_eq!(selected(&prefs), [99]);
        prefs.room_filter.live = Some(crate::room_filter::Live::Offline);
        assert!(selected(&prefs).is_empty());
    }
}
