//! 全部记录和已结束共用筛选项，选择后应用搜索框内容并回到第一页。
use super::*;
use crate::database::Query;

// 菜单使用类型化筛选值而非展示文案；状态中的中奖选项映射到账本共用的 wins 快捷条件。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    Days(u8),
    Kind(Option<&'static str>),
    Status(Option<&'static str>),
}

impl Filter {
    fn apply(self, query: &mut Query) {
        match self {
            Self::Days(days) => query.days = days,
            Self::Kind(kind) => query.kind = kind,
            Self::Status(status) => {
                // wins 与普通 status 互斥，切换到未中奖等状态时必须清掉旧中奖条件。
                query.wins = status == Some("win");
                query.status = status.filter(|&s| s != "win");
            }
        }
    }
}

const PERIODS: &[(&str, Filter)] = &[
    ("不限日期", Filter::Days(0)),
    ("今天", Filter::Days(1)),
    ("近 7 天", Filter::Days(7)),
    ("近 30 天", Filter::Days(30)),
];
const KINDS: &[(&str, Filter)] = &[
    ("全部类型", Filter::Kind(None)),
    ("天选", Filter::Kind(Some("anchor"))),
    ("红包", Filter::Kind(Some("red"))),
];
const STATUSES: &[(&str, Filter)] = &[
    ("全部状态", Filter::Status(None)),
    ("已中奖", Filter::Status(Some("win"))),
    ("未中奖", Filter::Status(Some("lose"))),
    ("已参与", Filter::Status(Some("joined"))),
    ("参与待确认", Filter::Status(Some("uncertain"))),
    ("结果未知", Filter::Status(Some("result_unknown"))),
    ("参与被拒绝", Filter::Status(Some("rejected"))),
    ("已跳过", Filter::Status(Some("skipped"))),
    ("已发现", Filter::Status(Some("found"))),
    ("已结束", Filter::Status(Some("ended"))),
];

impl LotteryApp {
    // 菜单捕获打开时的页面身份，回调再复核页面和恢复门禁，避免离开历史页后旧菜单仍改查询。
    // 选择任意筛选会同时应用搜索框草稿，并重新读取第一页；它不是仅修改当前已显示的一页。
    pub(super) fn history_tools(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let gate = self.data_directory_gate(cx);
        let query = &self.history_query;
        let status = if query.wins {
            Some("win")
        } else {
            query.status
        };
        let disabled = self.exiting || self.ui_suspended || gate.restore_pending_or_busy();
        let page = self.page;
        let menu = |id: &'static str,
                    hint: &'static str,
                    choices: &'static [(&'static str, Filter)],
                    selected: Filter| {
            let owner = cx.weak_entity();
            let label = choices
                .iter()
                .find(|(_, value)| *value == selected)
                .unwrap_or(&choices[0])
                .0;
            Button::new(id)
                .small()
                .label(label)
                .dropdown_caret(true)
                .accessibility_label(format!("{hint}，当前{label}"))
                .tooltip(hint)
                .disabled(disabled)
                .when(selected != choices[0].1, |b| {
                    b.bg(p.tint).text_color(p.accent)
                })
                .dropdown_menu(move |mut menu, _, _| {
                    for &(name, value) in choices {
                        let owner = owner.clone();
                        menu = menu.item(
                            PopupMenuItem::new(name)
                                .checked(selected == value)
                                .on_click(move |_, window, cx| {
                                    let _ = owner.update(cx, |ui, cx| {
                                        if ui.page != page
                                            || !ui.paged()
                                            || ui.exiting
                                            || ui.ui_suspended
                                            || ui.data_directory_gate(cx).restore_pending()
                                        {
                                            return;
                                        }
                                        value.apply(&mut ui.history_query);
                                        ui.history_query.search =
                                            ui.history_search.read(cx).value().trim().to_owned();
                                        ui.restart_history(window, cx);
                                    });
                                }),
                        );
                    }
                    menu.accessibility_label(hint)
                })
        };
        let edited = self.history_search.read(cx).value().trim() != query.search;
        let tools = row()
            .gap_2()
            .flex_wrap()
            .when_some(query.room, |r, room| {
                r.child(
                    Button::new("history-clear-room")
                        .small()
                        .label(format!("房间 {room} · 清除"))
                        .tooltip("清除此精确房间条件，保留其他筛选")
                        .disabled(disabled)
                        .on_click(cx.listener(move |ui, _, window, cx| {
                            if ui.page != page
                                || !ui.paged()
                                || ui.exiting
                                || ui.ui_suspended
                                || ui.data_directory_gate(cx).restore_pending_or_busy()
                            {
                                return;
                            }
                            ui.history_query.room = None;
                            ui.history_query.search =
                                ui.history_search.read(cx).value().trim().to_owned();
                            ui.restart_history(window, cx);
                        })),
                )
            })
            .child(menu(
                "history-period",
                "按本地更新日期筛选，近几天包含今天",
                PERIODS,
                Filter::Days(query.days),
            ))
            .child(menu(
                "history-kind",
                "按活动类型筛选",
                KINDS,
                Filter::Kind(query.kind),
            ))
            .child(menu(
                "history-status",
                "按记录的当前状态筛选",
                STATUSES,
                Filter::Status(status),
            ))
            .child(
                Button::new("history-reset")
                    .small()
                    .ghost()
                    .label("重置")
                    .tooltip("清空房间、关键词、日期、类型和状态筛选")
                    .disabled(disabled || (!query.filtered() && !edited))
                    .on_click(cx.listener(|ui, _, window, cx| {
                        if !ui.paged()
                            || ui.exiting
                            || ui.ui_suspended
                            || ui.data_directory_gate(cx).restore_pending_or_busy()
                        {
                            return;
                        }
                        ui.history_query = Query::default();
                        ui.history_search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        ui.restart_history(window, cx);
                    })),
            )
            .child(
                Button::new("claim-list")
                    .small()
                    .ml_auto()
                    .label("中奖跟进")
                    .tooltip("查看本机所有账号的中奖记录，标注进度和备注")
                    .disabled(disabled || self.preview || gate.claim_save)
                    .on_click(cx.listener(|ui, _, window, cx| ui.show_claims(window, cx))),
            )
            .child(
                Button::new("history-trends")
                    .small()
                    .label("中奖趋势")
                    .tooltip("查看本机所有账号近 7 天或 30 天的中奖和电池所得，不受当前筛选影响")
                    .disabled(disabled || self.preview)
                    .on_click(cx.listener(|ui, _, window, cx| ui.show_trends(window, cx))),
            )
            .child(
                Button::new("history-export")
                    .small()
                    .label(if gate.history_export {
                        "导出中…"
                    } else {
                        "导出 CSV"
                    })
                    .tooltip("将所有页的匹配记录导出到数据目录的 exports 文件夹，不包含账号 UID")
                    .disabled(self.history_controls_busy() || !self.history_export_ready(cx))
                    .on_click(cx.listener(|ui, _, _, cx| ui.export_history(cx))),
            );
        #[cfg(all(test, feature = "room-records-ui-test"))]
        let tools = tools.on_children_prepainted(|cells, _, _| {
            super::record_detail::room_record_tests::HISTORY_ACTIONS.set(cells)
        });
        tools
    }

    // 导出必须基于成功且非空的已执行查询；搜索框仍有未提交文本时，不能把旧结果当作新预览。
    fn history_export_ready(&self, cx: &App) -> bool {
        let gate = self.data_directory_gate(cx);
        self.paged()
            && !self.ui_suspended
            && !self.exiting
            && !gate.restore_pending_or_busy()
            && !gate.history_export
            && !self.history_error
            && self.history_result.total > 0
            && self.history_search.read(cx).value().trim() == self.history_query.search
    }

    // 冻结筛选与查询时刻，在后台导出所有匹配页；相对日期筛选沿用列表查询时的时间基准。
    // 导出会在数据目录生成 CSV，因此全局忙碌标记也参与恢复/退出协调，回调负责释放标记。
    fn export_history(&mut self, cx: &mut Context<Self>) {
        if self.history_busy || !self.history_export_ready(cx) {
            return;
        }
        self.history_exporting = true;
        cx.notify();
        let query = self.history_query.clone();
        let time = self.history_result.queried_at;
        let task = cx
            .background_executor()
            .spawn(async move { crate::database::export_history(&store::dir(), &query, time) });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |ui, cx| {
                ui.history_exporting = false;
                match result {
                    Ok((path, count)) => ui.report(
                        Ok(()),
                        format!("已导出 {count} 条记录至 {}", path.display()),
                        cx,
                    ),
                    Err(error) => ui.report(Err(error), "", cx),
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Filter, Query};

    #[test]
    fn history_status_picker_and_wins_shortcut_share_one_filter() {
        let mut query = Query::default();
        Filter::Status(Some("win")).apply(&mut query);
        assert!(query.wins && query.status.is_none());
        Filter::Kind(Some("anchor")).apply(&mut query);
        Filter::Days(7).apply(&mut query);
        Filter::Status(Some("lose")).apply(&mut query);
        assert!(!query.wins && query.status == Some("lose"));
        Filter::Status(None).apply(&mut query);
        assert!(!query.wins && query.status.is_none());
        assert_eq!((query.days, query.kind), (7, Some("anchor")));
    }
}
