//! 全局搜索：仅显式提交才生成快照；历史检索与历史页共用只读索引。
use super::view::{row, shortcuts::matches_setting, text, tool_title};
use super::*;
use crate::{
    database::{HistoryReader, Query},
    ledger::Record,
    room_filter::{Connection, RoomFilter},
    ui_layout::Palette,
};
use std::num::NonZeroU64;

const TAB: usize = 9;
const LIMIT: usize = 10;

#[derive(Default)]
pub(super) struct Search {
    input: Option<(Entity<InputState>, Subscription)>,
    query: String,
    rooms: Vec<RoomSnapshot>,
    settings: Vec<usize>,
    history: Vec<Record>,
    total: usize,
    pending: Option<Rc<String>>,
    error: Option<String>,
}

impl Search {
    fn ensure_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<LotteryApp>,
    ) -> Entity<InputState> {
        self.input
            .get_or_insert_with(|| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("房间号、主播、奖品、抽奖 ID、设置或页面")
                });
                let subscription = cx.subscribe_in(
                    &input,
                    window,
                    |ui, input, event: &InputEvent, window, cx| {
                        if ui.page != Page::Tools || ui.tools_tab != TAB {
                            return;
                        }
                        match event {
                            InputEvent::PressEnter { .. } => ui.submit_search(false, window, cx),
                            InputEvent::Change => {
                                if input.read(cx).value().trim().is_empty() {
                                    ui.search.clear();
                                }
                                cx.notify();
                            }
                            _ => {}
                        }
                    },
                );
                (input, subscription)
            })
            .0
            .clone()
    }

    // 清空展示不释放在途标记，避免清空再提交绕过单任务上限。
    fn clear(&mut self) {
        self.query.clear();
        self.rooms.clear();
        self.settings.clear();
        self.history.clear();
        self.total = 0;
        self.error = None;
    }

    fn accepts(&mut self, token: &Rc<String>) -> bool {
        if !self
            .pending
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(active, token))
        {
            return false;
        }
        self.pending = None;
        self.query == **token
    }
}

fn matching_rooms(
    ids: &[u64],
    snapshots: &[RoomSnapshot],
    prefs: &Preferences,
    query: &str,
) -> Vec<RoomSnapshot> {
    let mut rooms = Vec::new();
    crate::room_filter::sync_rooms(&mut rooms, ids, snapshots);
    let matches = RoomFilter::default().matcher(false, query);
    let lower = query.to_lowercase();
    rooms.retain(|r| {
        matches((0, r)).is_some()
            || (!query.starts_with('#')
                && ((r.anchor > 0 && r.anchor.to_string() == query)
                    || prefs.room_labels.get(&r.source).is_some_and(|label| {
                        label.group.to_lowercase().contains(&lower)
                            || label.note.to_lowercase().contains(&lower)
                    })))
    });
    rooms.sort_by_key(|r| (r.source.to_string() != query, r.id.to_string() != query));
    rooms.truncate(LIMIT);
    rooms
}

fn preview_match(r: &Record, q: &str) -> bool {
    r.room.to_string() == q
        || r.id.to_string() == q
        || [
            r.title.as_str(),
            r.display_title(),
            &r.info.host,
            &r.info.awards,
            &r.detail,
        ]
        .iter()
        .any(|s| s.contains(q))
}

fn record_query(r: &Record) -> Query {
    Query {
        room: NonZeroU64::new(r.room),
        search: r.id.to_string(),
        kind: match r.kind.as_str() {
            "red" => Some("red"),
            "anchor" => Some("anchor"),
            _ => None,
        },
        ..Default::default()
    }
}

const PAGES: &[(Page, usize, &str)] = &[
    (Page::Dashboard, 0, "监控工作台"),
    (Page::Pending, 0, "待参与"),
    (Page::Active, 0, "正在参与"),
    (Page::Ended, 0, "已结束"),
    (Page::History, 0, "全部记录 · 历史记录"),
    (Page::Medals, 0, "勋章墙"),
    (Page::Account, 0, "账号与数据"),
    (Page::Settings, 0, "偏好设置"),
    (Page::LogCenter, 0, "日志中心 · 运行动态"),
    (Page::LogArchive, 0, "历史日志"),
    (Page::LogNetwork, 0, "网络诊断"),
    (Page::Tools, 0, "运行工具 · 资源与诊断"),
    (Page::Tools, 1, "计划与提醒"),
    (Page::Tools, 2, "统计与维护"),
    (Page::Tools, 3, "配置方案"),
    (Page::Tools, 4, "连接健康"),
    (Page::Tools, 5, "极简挂机"),
    (Page::Tools, 6, "数据分析"),
    (Page::Tools, 7, "奖品台账"),
    (Page::Tools, 8, "通知历史"),
    (Page::Tools, 10, "工作台布局"),
];

impl LotteryApp {
    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.exiting || self.ui_suspended || window.has_active_dialog(cx) {
            return;
        }
        self.tools_tab = TAB;
        self.tools_scroll.set_offset(Default::default());
        self.navigate(Page::Tools, window, cx);
        self.search
            .ensure_input(window, cx)
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    fn search_active(&self, cx: &App) -> bool {
        self.page == Page::Tools
            && self.tools_tab == TAB
            && !self.exiting
            && !self.ui_suspended
            && !self.data_directory_gate(cx).restore_pending_or_busy()
    }

    fn submit_search(&mut self, refresh: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_active(cx) || window.has_active_dialog(cx) {
            return;
        }
        let input = self.search.ensure_input(window, cx);
        let value = input.read(cx).value();
        let q = value.trim();
        if q.is_empty() {
            self.search.clear();
            cx.notify();
            return;
        }
        if q.chars().take(129).count() > 128
            || q.contains('\0')
            || self.search.pending.is_some()
            || (!refresh && self.search.query == q && self.search.error.is_none())
        {
            return;
        }
        let lease = self.begin_data_read(cx, false);
        if !self.preview && lease.is_none() {
            return;
        }
        let (rooms, samples) = {
            let view = self.shared.lock().unwrap();
            (
                view.rooms.clone(),
                self.preview.then(|| view.records.clone()),
            )
        };
        self.search.clear();
        self.search.query = q.to_owned();
        self.search.rooms = matching_rooms(&self.config.rooms, &rooms, &self.ui_preferences, q);
        let lower = q.to_ascii_lowercase();
        self.search.settings = settings::SETTINGS
            .iter()
            .enumerate()
            .filter_map(|(i, d)| matches_setting(d, &lower).then_some(i))
            .collect();
        self.search.settings.sort_by_key(|&i| {
            let d = &settings::SETTINGS[i];
            (d.key != lower && d.label != q, !d.label.contains(q))
        });
        self.search.settings.truncate(LIMIT);
        self.tools_scroll.set_offset(Default::default());
        cx.notify();
        if let Some(mut records) = samples {
            records.retain(|r| preview_match(r, q));
            records.sort_by_key(|r| std::cmp::Reverse(r.updated));
            self.search.total = records.len();
            records.truncate(LIMIT);
            self.search.history = records;
            return;
        }
        let Some(lease) = lease else {
            return;
        };
        let token = Rc::new(q.to_owned());
        self.search.pending = Some(token.clone());
        let query = Query {
            search: q.to_owned(),
            limit: LIMIT,
            ..Default::default()
        };
        let task = cx.background_executor().spawn(async move {
            // 临时连接在工作线程上关闭，租约覆盖连接和回包，恢复时没有空闲连接锁库。
            let result = HistoryReader::default().page(&store::dir(), &query, crate::model::now());
            (result, lease)
        });
        cx.spawn(async move |weak, cx| {
            let (result, _lease) = task.await;
            let _ = weak.update(cx, |ui, cx| {
                if ui.search.accepts(&token) && !ui.exiting && !ui.restore_busy && !ui.preview {
                    match result {
                        Ok(h) => {
                            ui.search.total = h.total;
                            ui.search.history = h.rows;
                        }
                        Err(error) => {
                            ui.search.error = Some(format!("历史记录查询失败：{error}，请重试。"))
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn search_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let input = self.search.ensure_input(window, cx);
        let draft = input.read(cx).value();
        let q = draft.trim();
        let ready = self.search_active(cx) && !window.has_active_dialog(cx);
        let busy = self.search.pending.is_some();
        let invalid = q.chars().take(129).count() > 128 || q.contains('\0');
        let current = self.search.query == q;
        let mut body = div()
            .flex()
            .flex_col()
            .w_full()
            .gap_3()
            .text_sm()
            .child(
                row().flex_wrap().child(tool_title("全局搜索 · Ctrl+K")).child(
                    text(if self.preview {
                        "示例预览 · 仅检索内存样例"
                    } else {
                        "本机检索 · 历史记录区分大小写"
                    })
                    .text_color(p.muted),
                ),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(Input::new(&input).cleanable(true).aria_label("全局搜索")),
                    )
                    .child(
                        Button::new("global-search-submit")
                            .primary()
                            .label(if busy {
                                "查询中…"
                            } else if current && !q.is_empty() {
                                "刷新"
                            } else {
                                "搜索"
                            })
                            .disabled(!ready || invalid || busy || q.is_empty())
                            .on_click(cx.listener(|ui, _, w, cx| ui.submit_search(true, w, cx))),
                    ),
            );
        if !ready || invalid || !current {
            return body.child(
                text(if !ready {
                    "当前操作结束后可搜索。"
                } else if invalid {
                    "请输入不含空字符且不超过 128 字的关键词。"
                } else if busy {
                    "上次查询正在结束，请稍后按回车。"
                } else {
                    "按回车搜索房间、主播、奖品、设置和页面。"
                })
                .text_color(p.muted),
            );
        }
        let mut pages = row().flex_wrap().gap_2();
        let mut any = false;
        for (i, &(page, tab, title)) in PAGES.iter().enumerate() {
            if !title.contains(q) {
                continue;
            }
            any = true;
            pages = pages.child(
                Button::new(("global-page", i))
                    .small()
                    .label(title)
                    .on_click(cx.listener(move |ui, _, w, cx| {
                        if !ui.search_active(cx) || w.has_active_dialog(cx) {
                            return;
                        }
                        if page == Page::Tools {
                            ui.tools_tab = tab;
                            ui.tools_scroll.set_offset(Default::default());
                        }
                        ui.navigate(page, w, cx);
                    })),
            );
        }
        if any {
            body = body.child(text("页面")).child(pages);
        }
        if q.is_empty() {
            return body.child(
                text("输入关键词并按回车；房间支持 #原始房间号，设置仅查说明和选项，不查配置值。")
                    .text_color(p.muted),
            );
        }
        if !self.search.rooms.is_empty() {
            body = body.child(text(format!("监控房间 · 最多 {LIMIT} 项")));
            for (i, r) in self.search.rooms.iter().enumerate() {
                let source = r.source;
                let name = format!("#{source} · {} · {} · {}", r.id, r.name, r.title);
                body = body.child(
                    row()
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .child(
                            Button::new(("global-room", i))
                                .small()
                                .label("房间详情")
                                .on_click(cx.listener(move |ui, _, w, cx| {
                                    if !ui.search_active(cx) || w.has_active_dialog(cx) {
                                        return;
                                    }
                                    if !ui.config.rooms.contains(&source) {
                                        ui.report(
                                            Err(anyhow::anyhow!("房间已移除，请刷新搜索结果")),
                                            "",
                                            cx,
                                        );
                                        return;
                                    }
                                    let seed = RoomSnapshot {
                                        source,
                                        id: source,
                                        ..Default::default()
                                    };
                                    ui.show_room_detail(
                                        seed,
                                        Connection::Pending,
                                        None,
                                        ui.begin_data_read(cx, false),
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                );
            }
        }
        if !self.search.settings.is_empty() {
            let mut items = row().flex_wrap().gap_2();
            for &i in &self.search.settings {
                let def = settings::SETTINGS[i];
                items = items.child(
                    Button::new(("global-setting", i))
                        .small()
                        .label(format!("{} · {}", def.group, def.label))
                        .tooltip(def.help)
                        .on_click(cx.listener(move |ui, _, w, cx| {
                            if !ui.search_active(cx) || w.has_active_dialog(cx) {
                                return;
                            }
                            ui.changed_only = false;
                            ui.custom_only = false;
                            ui.setting_group = def.group;
                            ui.setting_search
                                .update(cx, |s, cx| s.set_value(def.key, w, cx));
                            ui.settings_scroll.set_offset(Default::default());
                            ui.navigate(Page::Settings, w, cx);
                        })),
                );
            }
            body = body
                .child(text(format!("偏好设置 · 最多 {LIMIT} 项")))
                .child(items);
        }
        if busy {
            return body.child(text("正在检索历史记录和奖品…").text_color(p.muted));
        }
        if let Some(error) = &self.search.error {
            return body.child(text(error.clone()).text_color(p.danger));
        }
        if self.search.history.is_empty()
            && !any
            && self.search.settings.is_empty()
            && self.search.rooms.is_empty()
        {
            return body.child(text("没有匹配结果，请换一个关键词。"));
        }
        let mut header = row().child(text(format!(
            "历史记录与奖品 · 共 {} 条，显示最近 {} 条",
            self.search.total,
            self.search.history.len()
        )));
        if !self.preview && self.search.total > 0 {
            let search = self.search.query.clone();
            header = header.child(
                Button::new("global-history-all")
                    .small()
                    .label("查看全部匹配")
                    .on_click(cx.listener(move |ui, _, w, cx| {
                        if !ui.preview
                            && ui.search_active(cx)
                            && !w.has_active_dialog(cx)
                            && ui.search.query == search
                        {
                            ui.navigate_with_history(
                                Page::History,
                                Some(Query {
                                    search: search.clone(),
                                    ..Default::default()
                                }),
                                w,
                                cx,
                            );
                        }
                    })),
            );
        }
        body = body.child(header);
        for (i, r) in self.search.history.iter().enumerate() {
            let query = record_query(r);
            let summary = format!(
                "{} · {} · {}",
                r.display_title(),
                r.info.host,
                r.info.awards
            );
            let ids = format!("账号 {} · 房间 {} · 抽奖 ID {}", r.uid, r.room, r.id);
            body = body.child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(summary))
                            .child(div().text_xs().text_color(p.muted).child(ids)),
                    )
                    .child(
                        Button::new(("global-record", i))
                            .small()
                            .label("查同房间编号")
                            .tooltip("按房间、类型和抽奖编号检索所有账号，文本也可能匹配该编号")
                            .disabled(self.preview)
                            .on_click(cx.listener(move |ui, _, w, cx| {
                                if !ui.preview && ui.search_active(cx) && !w.has_active_dialog(cx) {
                                    ui.navigate_with_history(
                                        Page::History,
                                        Some(query.clone()),
                                        w,
                                        cx,
                                    );
                                }
                            })),
                    ),
            );
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::{matching_rooms, preview_match, record_query, Search};
    use crate::{model::RoomSnapshot, ui_layout::Preferences};
    use std::rc::Rc;

    #[test]
    fn clearing_does_not_free_the_reader_slot_or_accept_a_stale_result() {
        let mut state = Search::default();
        assert!(state.input.is_none());
        let token = Rc::new(String::from("主播"));
        state.pending = Some(token.clone());
        state.query = (*token).clone();
        assert!(!state.accepts(&Rc::new(state.query.clone())));
        state.clear();
        assert!(state.pending.is_some());
        assert!(!state.accepts(&token));
        assert!(state.pending.is_none());
    }

    #[test]
    fn room_search_keeps_configured_sources_and_missing_snapshots() {
        let rooms = [RoomSnapshot {
            source: 42,
            id: 666,
            name: "test主播".into(),
            ..Default::default()
        }];
        let prefs = Preferences::default();
        assert_eq!(matching_rooms(&[42], &rooms, &prefs, "TEST")[0].source, 42);
        assert_eq!(matching_rooms(&[42], &rooms, &prefs, "666")[0].source, 42);
        assert!(matching_rooms(&[43], &rooms, &prefs, "主播").is_empty());
        assert_eq!(matching_rooms(&[43], &rooms, &prefs, "#43")[0].id, 43);
    }

    #[test]
    fn preview_and_navigation_include_awards_and_host() {
        let (_, shared, _) = super::preview::sample();
        let mut record = shared.lock().unwrap().records[0].clone();
        record.info.awards = "限定马克杯".into();
        record.info.host = "测试主播".into();
        assert!(preview_match(&record, "限定马克杯"));
        assert!(preview_match(&record, "测试主播"));
        let query = record_query(&record);
        assert_eq!(query.room.unwrap().get(), record.room);
        assert_eq!(query.search, record.id.to_string());
        assert_eq!(query.page, 0);
        assert!(!query.ended && !query.wins);
    }
}
