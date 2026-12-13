//! GPUI 主窗口渲染树：导航、工作台、参与记录、账号及设置表单。
//!
//! 只读取展示快照并绑定交互，配置持久化、线程停止等状态变更统一调用父模块的方法。
use super::room_filter::{Connection, Live, RoomFilter};
use super::*;
use gpui_kit::{
    assets::IconName,
    component::menu::{DropdownMenu, PopupMenuItem},
    component::{tooltip::Tooltip, WindowExt as _},
};

use crate::ui_layout::{self, Palette};

#[cfg(test)]
#[path = "ui_render_tests.rs"]
mod render_tests;

#[track_caller]
fn text(value: impl Into<SharedString>) -> Stateful<Div> {
    let value = value.into();
    let caller = std::panic::Location::caller();
    // 辅助函数可能在没有独立键值父元素的环境中生成多个标签。
    // 将调用位置和文本一起纳入元素身份，降低不同无障碍标签共用身份的风险。
    let id: SharedString = format!("label:{}:{}:{}", caller.file(), caller.line(), value).into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(value.clone())
        .child(value)
}
fn icon(name: IconName) -> Icon {
    Icon::new(name).size_4()
}
fn row() -> Div {
    div().flex().items_center().gap_3()
}
fn col() -> Div {
    div().flex().flex_col().gap_3()
}
fn card(p: Palette) -> Div {
    col()
        .p_5()
        .bg(p.panel)
        .border_1()
        .border_color(p.line)
        .rounded_xl()
}
#[track_caller]
fn badge(label: impl Into<SharedString>, color: Hsla, p: Palette) -> Div {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .bg(p.wash(color))
        .text_color(color)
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
        .child(
            div()
                .p_3()
                .rounded_xl()
                .bg(p.tint)
                .text_color(p.accent)
                .child(Icon::new(name).size_6()),
        )
        .child(div().font_weight(FontWeight::SEMIBOLD).child(text(title)))
        .child(div().text_sm().text_color(p.muted).child(text(body)))
}
/// 悬停时限制长文本行数，打开详情后保留完整内容和独立滚动区。
fn detail_body(entry: &RecordRow, p: Palette, compact: bool) -> Div {
    let title = entry.record.display_title();
    let title = if title.is_empty() { entry.kind_label.clone() } else { title.to_owned() };
    col()
        .w_full()
        .gap_1()
        .text_sm()
        .text_color(p.ink)
        .child(
            row().p_3().mb_1().bg(p.soft).rounded_lg()
                .child(div().flex_1().min_w_0().font_weight(FontWeight::SEMIBOLD)
                    .child(text(title).when(compact, |t| t.line_clamp(2))))
                .child(badge(entry.status_label, LotteryApp::record_color(entry, p), p)),
        )
        .children(entry.detail_fields().into_iter().map(|(label, value)| {
            row().id(label).items_start().gap_2().px_2().flex_shrink_0().when(!compact, |r| r.py_1())
                .child(div().w(rems(5.)).flex_shrink_0().text_color(p.muted).child(text(label)))
                .child(div().flex_1().min_w_0().child(text(value).when(compact, |t| t.line_clamp(2))))
        }))
}

fn show_record(item: Rc<RecordRow>, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, window, cx| {
        dialog.title(format!("{}详情", item.kind_label))
            .width((cx.theme().font_size * 32.).min(window.viewport_size().width * 0.9))
            .child(div().id("record-detail-scroll").overflow_y_scroll()
                .max_h(window.viewport_size().height * 0.65)
                .child(detail_body(&item, Palette::new(cx), false)))
    });
}

fn record_hover(target: Stateful<Div>, entry: &Rc<RecordRow>, p: Palette) -> Stateful<Div> {
    let entry = entry.clone();
    target.tooltip_show_delay(Duration::from_millis(400)).hoverable_tooltip(move |window, cx| {
        let entry = entry.clone();
        Tooltip::element(move |window, cx| {
            let width = (cx.theme().font_size * 26.).min(window.viewport_size().width * 0.85);
            col().w(width).gap_2().p_2()
                .child(detail_body(&entry, p, true).max_h(window.viewport_size().height * 0.75).overflow_hidden())
                .child(div().text_xs().text_color(p.accent).child(text("点击记录上的详情按钮可查看完整内容")))
        }).bg(p.panel).border_color(p.line).rounded_lg().build(window, cx)
    })
}

impl Page {
    fn help(self) -> &'static str {
        match self {
            Self::Dashboard => "工作台 · 管理监控房间，查看直播状态和运行日志。",
            Self::Pending => "待参与 · 尚未开奖的未参与和已跳过活动。打开列表不会提交参与。",
            Self::Active => "正在参与 · 查看已参与或提交后仍待确认的活动。",
            Self::Ended => "已结束 · 查看开奖结果和补查状态。结果未知时请核对官方记录。",
            Self::History => "全部记录 · 查看本机保留的各账号抽奖记录。",
            Self::Medals => "勋章墙 · 查看每日任务。可选进入时点赞已保存的直播主播，弹幕需手动启动。",
            Self::Account => "账号与数据 · 更新账号、导入或导出配置、编辑 JSON。",
            Self::Settings => "偏好设置 · 调整参与条件、监控频率、通知、日志和界面。",
        }
    }
}

impl LotteryApp {
    fn content_width(&self, window: &Window) -> f32 {
        ui_layout::content_width(f32::from(window.viewport_size().width), self.config.ui_font_size as f32 / 14., self.ui_preferences.sidebar_collapsed)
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
                            .child(text(if self.preview {
                                "B站直播抽奖助手 · 示例预览"
                            } else {
                                "B站直播抽奖助手"
                            })),
                    ),
            )
    }
    pub(super) fn activate_notice(&mut self, target: crate::notification::Target, window: &mut Window, cx: &mut Context<Self>) {
        use crate::notification::Target;
        if self.exiting || self.preview { return; }
        // 兼容托盘通知由助手打开网页，成功时保持原有窗口显隐状态。
        if let Target::Room(room) = target {
            if self.open_room(room, cx) { return; }
        }
        if let Some(native) = self.native { native.restore(window); }
        self.sync_visibility(window, cx);
        match target {
            Target::Room(_) => self.navigate(Page::Dashboard, window, cx),
            Target::Settings => {
                self.setting_group = "系统通知";
                self.settings_scroll.set_offset(point(px(0.), px(0.)));
                self.navigate(Page::Settings, window, cx);
            }
            Target::Logs => {
                self.navigate(Page::Dashboard, window, cx);
                if self.expanded_panel != Some(DashboardPanel::Logs) {
                    self.toggle_panel(DashboardPanel::Logs, window, cx);
                }
                self.resume_log_following(cx);
            }
            Target::Record(key) => {
                let row = key.find(&self.shared.lock().unwrap().records).cloned();
                let now = crate::model::now();
                let page = match &row {
                    Some(r) if crate::lottery_display::ended(r, now) => Page::Ended,
                    Some(r) if r.awaiting_result() => Page::Active,
                    Some(r) if r.status == "rejected" => Page::Pending,
                    _ => Page::History,
                };
                self.navigate(page, window, cx);
                if let Some(row) = row {
                    show_record(Rc::new(crate::lottery_display::record_row(&row, now)), window, cx);
                } else {
                    self.report(Err(anyhow::anyhow!("当前记录中找不到这场抽奖，已打开全部记录")), "", cx);
                }
            }
        }
    }

    /// 切页释放离开页的展示资源并刷新目标页；不销毁设置输入实体或停止后台业务。
    fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let entering_medals = self.page != page && page == Page::Medals;
        if self.page != page {
            self.record_scroll = Default::default();
            self.clear_history();
            self.history_query.page=0;
            self.pending_filter = PendingFilter::All;
            if self.page == Page::Dashboard {
                self.release_dashboard_view();
            }
        }
        self.page = page;
        self.last_revision = u64::MAX;
        self.medal_panel.update(cx, |panel, cx| {
            if entering_medals {
                panel.on_enter(self.config.request_gap_ms, cx);
            }
            panel.tick(window, cx, page == Page::Medals && !self.ui_suspended);
        });
        self.refresh(window, cx);
        cx.notify();
    }
    /// 收起时保留图标、计数、无障碍名称和提示；侧栏折叠偏好单独持久化。
    fn sidebar(&self, p: Palette, short: bool, cx: &mut Context<Self>) -> Div {
        let collapsed = self.ui_preferences.sidebar_collapsed;
        let scale = self.config.ui_font_size as f32 / 14.;
        let pages = [
            (Page::Dashboard, IconName::LayoutDashboard, "工作台"),
            (Page::Pending, IconName::Hourglass, "待参与"),
            (Page::Active, IconName::Radio, "正在参与"),
            (Page::Ended, IconName::CircleCheck, "已结束"),
            (Page::History, IconName::List, "全部记录"),
            (Page::Medals, IconName::Gift, "勋章墙"),
            (Page::Account, IconName::UserRound, "账号与数据"),
            (Page::Settings, IconName::Settings2, "偏好设置"),
        ];
        let nav = pages.into_iter().map(|(page, name, label)| {
            let selected = self.page == page;
            let count = match page {
                Page::Pending => Some(self.panels.pending_count),
                Page::Active => Some(self.panels.active_count),
                Page::Ended => Some(self.panels.ended_count),
                Page::History => Some(self.panels.history_count),
                _ => None,
            };
            Button::new(("nav", page as usize))
                .ghost()
                .accessibility_label(label)
                .toggled(selected)
                .w_full()
                .px(if collapsed { px(0.) } else { px(12. * scale) })
                .h(px(if short { 34. } else if collapsed { 38. } else { 42. } * scale))
                .rounded_lg()
                .bg(if selected { p.tint } else { p.panel })
                .text_color(if selected { p.accent } else { p.muted })
                .tooltip(page.help())
                .tooltip_placement(gpui_kit::component::Placement::Right)
                .when(collapsed, |button| button.tooltip_show_delay(Duration::from_millis(250)))
                .on_click(cx.listener(move |ui, _, window, cx| ui.navigate(page, window, cx)))
                .child(
                    row()
                        .relative()
                        .w_full()
                        .h_full()
                        .when(collapsed, |row| row.justify_center())
                        .child(Icon::new(name).size_5())
                        .when(!collapsed, |row| {
                            row.gap_2().child(div().flex_1().min_w_0().text_base()
                                .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD)).child(text(label)))
                                .children(count.map(|n| div().text_xs().px_1().min_w(rems(1.5)).text_center()
                                    .rounded_md().bg(if selected { p.panel } else { p.soft }).child(text(n.to_string()))))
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
                                    .text_center()
                                    .text_size(px(9. * scale))
                                    .child(text(if n > 99 { "99+".into() } else { n.to_string() }))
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
            .py(if collapsed {
                px(8. * scale)
            } else {
                px(12. * scale)
            })
            .px(if collapsed {
                px(8. * scale)
            } else {
                px(12. * scale)
            })
            .bg(p.panel)
            .border_r_1()
            .border_color(p.line)
            .child(
                row()
                    .py(if collapsed || short {
                        px(4. * scale)
                    } else {
                        px(12. * scale)
                    })
                    .mb(if collapsed || short {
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
            .child(
                col()
                    .id("sidebar-navigation")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_1()
                    .children(nav.enumerate().map(|(i, button)| {
                        col().gap_0().flex_shrink_0()
                            .when(!short && (i == 5 || i == 6), |d| d.mt_2().pt_2().border_t_1().border_color(p.line))
                            .child(button)
                    })),
            )
            .child(
                row().id("free-activities").justify_center().gap_2().text_xs().mb_2().py_1()
                    .rounded_lg().bg(p.wash(p.green)).text_color(p.green)
                    .child(icon(IconName::ShieldCheck))
                    .when(!collapsed, |r| r.child(text("仅参与免费活动")))
                    .tooltip(|window, cx| Tooltip::new("仅参与免费活动。自动参与天选和红包需在偏好设置中分别开启。").build(window, cx)),
            )
            .child(
                Button::new("hide-tray")
                    .ghost()
                    .w_full()
                    .when(collapsed, |button| button.h(px(26. * scale)))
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
                    .when(collapsed, |button| button.h(px(26. * scale)))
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
                    .on_click(cx.listener(|ui, _, _, cx| ui.request_exit(cx))),
            )
    }
    fn header(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let running = self.runner.is_some();
        let sidebar_action = if self.ui_preferences.sidebar_collapsed {
            "展开侧边栏"
        } else {
            "收起侧边栏"
        };
        row()
            .w_full()
            .justify_between()
            .gap_2()
            .child(
                Button::new("toggle-sidebar")
                    .ghost()
                    .icon(if self.ui_preferences.sidebar_collapsed {
                        IconName::PanelLeftOpen
                    } else {
                        IconName::PanelLeftClose
                    })
                    .accessibility_label(sidebar_action)
                    .tooltip(sidebar_action)
                    .aria_expanded(!self.ui_preferences.sidebar_collapsed)
                    .on_click(cx.listener(|ui, _, _, cx| ui.toggle_sidebar(cx))),
            )
            .child(
                col().gap_1().flex_1().min_w_0().child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::BOLD)
                        .child(text(self.page.title())),
                ),
            )
            .when(self.page == Page::Dashboard, |header| header.child(
                Button::new("quick-medal-like")
                    .small()
                    .label("快捷点赞")
                    .tooltip("打开勋章墙，用本账号已保存的名单点赞正在直播的主播。临时勾选不参与。")
                    .disabled(self.preview || self.exiting || self.stopping || self.medal_panel.read(cx).busy())
                    .on_click(cx.listener(|ui, _, window, cx| {
                        if ui.exiting || ui.stopping || ui.preview || ui.medal_panel.read(cx).busy() { return; }
                        ui.medal_panel.update(cx, |panel, cx| panel.quick_like(ui.config.request_gap_ms, cx));
                        ui.navigate(Page::Medals, window, cx);
                    }))
            ))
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
            .child(badge(
                if self.restoring {
                    "正在恢复记录"
                } else if self.stopping {
                    "正在暂停"
                } else if running {
                    "监控运行中"
                } else {
                    "监控已暂停"
                },
                if self.stopping { p.amber } else if running { p.green } else { p.muted },
                p,
            ))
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
                        "结束本轮监控和勋章任务，等待已发送的请求返回。\n如需保留勋章队列，请用勋章墙内的「暂停」。"
                    } else if self.dirty || self.json_dirty {
                        "请先处理未保存的设置和 JSON 修改，再启动监控。"
                    } else {
                        "验证账号并监控所有已添加房间。是否自动参与取决于已保存的设置。"
                    })
                    .disabled(self.preview || self.restoring || self.stopping || self.exiting)
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        if running {
                            ui.stop(cx);
                        } else {
                            ui.start(cx);
                        }
                    })),
            )
    }
    fn stats(&self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let narrow = self.content_width(window) < 770.;
        let dense = self.config.compact_layout || window.viewport_size().height < window.rem_size() * 46.;
        let metrics = [
            (
                "监控房间",
                self.config.rooms.len(),
                "已添加的直播间",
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
        row().gap_3().when(narrow, |row| row.gap_2()).children(metrics.into_iter().enumerate().map(
            |(index, (title, count, hint, name, page))| {
                let tone = match page {
                    Page::Pending => p.amber,
                    Page::Active => p.green,
                    Page::Ended => p.blue,
                    Page::History => p.muted,
                    _ => p.accent,
                };
                card(p)
                    .id(("metric", index))
                    .tooltip(move |window, cx| Tooltip::new(page.help()).build(window, cx))
                    .flex_1()
                    .min_w_0()
                    .p(px(if narrow || dense { 8. } else { 14. }))
                    .gap_1()
                    .when(index == 0, |tile| tile.bg(p.tint).border_color(p.accent.opacity(0.22)))
                    .cursor_pointer()
                    .hover(move |style| style.border_color(p.accent))
                    .on_click(cx.listener(move |ui, _, window, cx| ui.navigate(page, window, cx)))
                    .child(
                        row()
                            .justify_between()
                            .text_color(p.muted)
                            .text_sm()
                            .child(text(title))
                            .when(!narrow, |row| row.child(div().rounded_md().p_1().bg(p.wash(tone)).text_color(tone).child(icon(name)))),
                    )
                    .child(
                        div()
                            .when(dense, |d| d.text_xl())
                            .when(!dense, |d| d.text_2xl())
                            .when(index == 0, |d| d.text_color(p.accent))
                            .font_weight(FontWeight::BOLD)
                            .child(text(count.to_string())),
                    )
                    .when(!narrow && !dense, |container| {
                        container.child(div().text_xs().text_color(p.muted).child(text(hint)))
                    })
            },
        ))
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
            .accessibility_label(format!("按{title}筛选，当前{}", selected.map_or("全部", label)))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for choice in std::iter::once(None).chain(choices.map(Some)) {
                    let app = app.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.map_or("全部", label))
                            .checked(choice == selected)
                            .on_click(move |_, _, cx| {
                                let _ = app.update(cx, |ui, cx| {
                                    set(&mut ui.room_filter, choice);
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
            .gap_2()
            .px_4()
            .pb_3()
            .flex_shrink_0()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.room_search)
                        .small()
                        .prefix(icon(IconName::Search))
                        .aria_label("搜索房间号、主播或直播间标题")
                        .cleanable(true),
                ),
            )
            .child(Self::room_status_menu(
                "直播状态",
                "按最近一次查询的开播状态筛选。待确认表示暂时没有直播状态。",
                self.room_filter.live,
                Live::ALL,
                Live::label,
                |filter, value| filter.live = value,
                cx,
            ))
            .child(Self::room_status_menu(
                "连接状态",
                "监听中表示已连接弹幕。轮询中表示定时检查，仍在监控。",
                self.room_filter.connection,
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
                    .tooltip("清除搜索词和两项状态筛选，保留所有监控房间。")
                    .disabled(!active)
                    .on_click(cx.listener(|ui, _, window, cx| ui.clear_room_filter(window, cx))),
            )
    }
    fn room_rows(
        &self,
        entries: &[room_filter::RoomRow],
        stacked: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let disabled = self.stopping || self.exiting;
        entries.iter().map(|entry| {
            let snapshot = &self.rooms[entry.index];
            let room = snapshot.source;
            let name = if snapshot.name.is_empty() { "正在读取" } else { &snapshot.name };
            let title = if snapshot.title.is_empty() { "—" } else { &snapshot.title };
            let full_title = format!("{name} · {title}");
            row()
                .id(("room-row", room))
                .w_full()
                .min_w_0()
                .h(rems(if stacked { 3.5 } else if self.config.compact_layout { 2.5 } else { 3. }))
                .gap_2()
                .flex_shrink_0()
                .px_3()
                .pr_5()
                .text_sm()
                .border_b_1()
                .border_color(p.line)
                .hover(move |style| style.bg(p.soft))
                .child(
                    div()
                        .w(rems(5.))
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(p.muted)
                        .child(text(room.to_string()).truncate().tooltip(move |window, cx| Tooltip::new(format!("房间号 {room}")).build(window, cx))),
                )
                .child(row().id(("room-info",room)).flex_1().min_w_0().gap_2()
                    .when(stacked, |r| r.flex_col().items_stretch().gap_0())
                    .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
                    .child(text(name.to_owned()).truncate().font_weight(FontWeight::MEDIUM)
                        .when(!stacked, |d| d.w(rems(8.5)).flex_shrink_0()))
                    .child(text(title.to_owned()).truncate().text_color(p.muted)
                        .when(stacked, |d| d.text_xs()).when(!stacked, |d| d.flex_1().min_w_0())),
                )
                .child(div().flex().w(rems(4.25)).flex_shrink_0().child(badge(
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
                        .w(rems(3.5))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(if entry.connection == Connection::Listening {
                            p.green
                        } else {
                            p.muted
                        })
                        .child(text(entry.connection.label())),
                )
                .child(
                    row()
                        .w(rems(6.5))
                        .flex_shrink_0()
                        .gap_0()
                        .child(
                            Button::new(("live-notice",room)).ghost().small().icon(IconName::Bell)
                                .accessibility_label(format!("房间 {room} 开播提醒"))
                                .when(self.config.live_notice_rooms.contains(&room), |button| button.bg(p.tint).text_color(p.accent))
                                .toggled(self.config.live_notice_rooms.contains(&room))
                                .tooltip(if self.config.live_notice_rooms.contains(&room){"关闭开播提醒"}else{"开启开播提醒"})
                                .disabled(disabled)
                                .on_click(cx.listener(move |ui,_,window,cx|ui.toggle_live_notice(room,window,cx))),
                        )
                        .child(
                            Button::new(("open-room", room))
                                .ghost()
                                .small()
                                .icon(IconName::ExternalLink)
                                .accessibility_label(format!("打开直播间 {room}"))
                                .tooltip("打开直播间")
                                .disabled(self.preview)
                                .on_click(cx.listener(move |ui, _, _, cx| { ui.open_room(room, cx); })),
                        )
                        .child(
                            Button::new(("remove-room", room))
                                .ghost()
                                .small()
                                .icon(IconName::Trash)
                                .accessibility_label(format!("移除房间 {room}"))
                                .tooltip("从监控列表移除这个房间并保存。已有抽奖记录会保留。")
                                .disabled(disabled)
                                .on_click(cx.listener(move |ui, _, window, cx| {
                                    ui.remove_room(room, window, cx)
                                })),
                        ),
                )
        }).collect()
    }

    /// 工作台中房间列表和日志分别滚动；短窗口压缩日志高度，给房间列表保留空间。
    fn dashboard(&self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let disabled = self.stopping || self.exiting;
        let short_window = window.viewport_size().height < window.rem_size() * 47.5;
        let expanded = self.expanded_panel == Some(DashboardPanel::Rooms);
        let stacked = !expanded && self.content_width(window) < 680.;
        let search = self.room_search.read(cx).value();
        let filtering = self.room_filter != RoomFilter::default() || !search.trim().is_empty();
        let visible = self.room_filter.rows(&self.rooms, self.runner.is_some() || self.preview, &search);
        let count = if filtering {
            badge(format!("{} / {}", visible.len(), self.rooms.len()), p.accent, p).bg(p.tint)
        } else {
            badge(self.rooms.len().to_string(), p.muted, p)
        };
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
                            .on_click(cx.listener(|ui, _, window, cx| {
                                ui.clear_room_filter(window, cx)
                            })),
                    )
            };
            div().id("empty-rooms").flex_1().min_h_0().overflow_y_scroll().child(placeholder)
        } else {
            // 筛选结果只含快照下标和状态。固定行高使 GPUI 可以直接定位可见区间。
            let rooms = uniform_list(
                "room-list",
                visible.len(),
                cx.processor(move |ui, range: std::ops::Range<usize>, _, cx| {
                    ui.room_rows(&visible[range], stacked, p, cx)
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
        let rooms =
                card(p)
                    .p_0()
                    .gap_0()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        row()
                            .px_4()
                            .py_2().gap_2()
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
                                    .when(!stacked, |b| b.label("添加"))
                                    .tooltip("输入房间号或直播间链接后添加并保存。监控运行中也可添加。")
                                    .disabled(disabled)
                                    .on_click(
                                        cx.listener(|ui, _, window, cx| ui.add_room(window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("toggle-room-filter")
                                    .icon(IconName::ListFilter)
                                    .accessibility_label("筛选直播间")
                                    .aria_expanded(self.room_filter_open)
                                    .when(!stacked, |b| b.label(if filtering { "已筛选" } else { "筛选" }))
                                    .toggled(self.room_filter_open)
                                    .tooltip(if self.room_filter_open { "收起筛选栏，保留条件。" } else { "按名称、房间号或状态筛选。隐藏的房间仍会被监控。" })
                                    .when(filtering || self.room_filter_open, |button| {
                                        button.bg(p.tint).text_color(p.accent)
                                    })
                                    .on_click(cx.listener(|ui, _, window, cx| {
                                        ui.room_filter_open = !ui.room_filter_open;
                                        if ui.room_filter_open {
                                            ui.room_search.read(cx).focus_handle(cx).focus(window, cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("toggle-room-fullscreen")
                                    .small().ghost()
                                    .icon(if expanded { IconName::Minimize } else { IconName::Maximize })
                                    .accessibility_label(if expanded { "退出直播间全屏" } else { "直播间全屏" })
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
                    .when(self.room_filter_open, |panel| {
                        panel.child(self.room_filter_bar(filtering, cx))
                    })
                    .child(
                        row()
                            .h_8()
                            .px_3()
                            .gap_2()
                            .flex_shrink_0()
                            .pr_5()
                            .bg(p.soft)
                            .text_xs()
                            .text_color(p.muted)
                            .child(div().w(rems(5.)).flex_shrink_0().child(text("房间号")))
                            .when(!stacked, |r| r.child(div().w(rems(8.5)).flex_shrink_0().child(text("主播"))))
                            .child(div().flex_1().min_w_0().child(text(if stacked { "主播 / 直播间标题" } else { "直播间标题" })))
                            .child(div().w(rems(4.25)).flex_shrink_0().child(text("直播状态")))
                            .child(div().w(rems(3.5)).flex_shrink_0().child(text("连接")))
                            .child(div().w(rems(6.5)).flex_shrink_0().child(text("操作"))),
                    )
                    .child(room_list);
        if expanded {
            return rooms;
        }
        col()
            .gap_3()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(div().flex_shrink_0().child(self.stats(p, window, cx)))
            .child(rooms)
            .child(self.log_panel(p, cx).flex_shrink_0().h(px(if short_window {
                116.
            } else if self.config.compact_layout {
                166.
            } else {
                196.
            })))
    }

    fn log_panel(&self, p: Palette, cx: &Context<Self>) -> Div {
        let (icon, label, hint) = if self.expanded_panel == Some(DashboardPanel::Logs) {
            (IconName::Minimize, "退出日志全屏", "退出全屏  Ctrl + Alt + Enter / Esc")
        } else {
            (IconName::Maximize, "日志全屏", "全屏  Ctrl + Alt + Enter")
        };
        card(p)
            .p_0()
            .gap_0()
            .overflow_hidden()
            .child(
                row().px_4().h(px(42.)).flex_shrink_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(text("运行动态")))
                    .child(badge(format!("{} / {} 条", self.logs.len(), self.config.log_limit), p.muted, p))
                    .child(div().flex_1())
                    .child(if self.log_following {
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
                    })
                    .child(Button::new("toggle-log-fullscreen")
                        .small().ghost().icon(icon)
                        .accessibility_label(label).tooltip(hint)
                        .on_click(cx.listener(|ui, _, window, cx| {
                            ui.toggle_panel(DashboardPanel::Logs, window, cx)
                        }))),
            )
            .child(self.logs(p, cx))
    }
    fn logs(&self, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        if self.logs.is_empty() {
            return row().id("empty-logs").flex_1().min_h_0().justify_center().gap_2()
                .text_sm().text_color(p.muted).child(icon(IconName::Activity))
                .child(text("启动监控后，这里会显示连接状态和活动进展"));
        }
        let ui = cx.entity();
        let scroll = self.log_scroll.clone();
        let previous_width = scroll.viewport_bounds().size.width;
        let row_height = log_row_height(&self.config);
        let logs = div()
            .size_full()
            .child(list(scroll.clone(), move |index, _, cx| {
                let owner = ui.clone();
                let ui = ui.read(cx);
                let line = &ui.logs[index];
                let selected = line.clone();
                let (time, message) = data::log_fields(line);
                // 工作台和底部只使用事件分类，避免把“失败 0”的汇总当作新警告。
                let (label, color) = match line.event {
                    LogEvent::Always => ("警告", p.danger),
                    LogEvent::Win => ("结果", p.green),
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
                    LogEvent::Start(_) | LogEvent::End(_) => ("请求", p.muted),
                    LogEvent::Response(_) => ("响应", p.muted),
                };
                row()
                    .id(("log", line.id))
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
                            .child(text(message.to_string())),
                    )
                    .child(Button::new(("log-details", line.id))
                        .small().ghost().label("详情")
                        .accessibility_label("查看运行动态详情")
                        .tooltip("查看并复制已保留的日志详情，按 Esc 关闭")
                        .on_click(move |_, window, cx| {
                            let detail: SharedString = data::log_detail(&selected, &owner.read(cx).logs).into();
                            let title = if selected.request.is_some() { "请求详情" } else { "运行动态详情" };
                            let copied = Rc::new(std::cell::Cell::new(false));
                            window.open_dialog(cx, move |dialog, window, cx| {
                                let copy = detail.clone();
                                let copied = copied.clone();
                                dialog.title(title)
                                    .width((cx.theme().font_size * 36.).min(window.viewport_size().width * 0.9))
                                    .child(div().id("log-detail-scroll").overflow_y_scroll()
                                        .max_h(window.viewport_size().height * 0.55)
                                        .rounded_lg().p_3().bg(p.soft).text_color(p.ink)
                                        .text_sm().child(text(detail.clone())))
                                    .child(row().justify_end().child(Button::new("copy-log-detail")
                                        .small().icon(IconName::Copy).label(if copied.get() { "已复制" } else { "复制详情" })
                                        .on_click(move |_, window, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string()));
                                            copied.set(true);
                                            window.refresh();
                                        })))
                            });
                        }))
                    .into_any_element()
            }).size_full())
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
                    .tooltip("打开完整抽奖详情，可滚动查看。按 Esc 关闭。")
                    .when(labels, |button| button.label("详情"))
                    .on_click(move |_, window, cx| show_record(details.clone(), window, cx)),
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
                    .on_click(cx.listener(move |ui, _, _, cx| { ui.open_room(room, cx); })),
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
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        #[cfg(test)]
        crate::ui_scroll::BUILT_ITEMS.with(|count| count.set(count.get() + 1));
        let is_card = mode == ViewMode::Cards;
        let inline = !is_card && width >= 650.;
        let compact = self.config.compact_layout;
        let color = Self::record_color(entry, p);
        let key: SharedString = entry.record.key().into();
        let container = if is_card {
            card(p).id(key)
                .px(if compact { rems(0.625) } else { rems(0.875) })
                .py(if compact { rems(0.375) } else { rems(0.625) })
                .hover(move |style| style.border_color(p.accent))
        } else {
            col().id(key)
                .px_3()
                .py(px(if compact { 8. } else { 12. }))
                .border_b_1()
                .border_color(p.line)
                .hover(move |style| style.bg(p.soft))
        };
        let actions = row()
            .gap_2()
            .min_w_0()
            .when(is_card && compact, |bar| bar.gap_1())
            .when(is_card, |bar| bar.mt_auto())
            .when(!inline, |bar| bar.flex_wrap().justify_between().pt_1().border_t_1().border_color(p.line))
            .child(
                row().gap_1().text_xs().text_color(color)
                    .child(icon(IconName::Clock))
                    .child(text(entry.draw_label())),
            )
            .child(
                self.record_actions(entry, is_card && width >= 520., cx)
                    .when(is_card, |buttons| buttons.ml_auto()),
            );
        let mut heading = row()
            .gap_2()
            .min_w_0()
            .child(badge(entry.kind_label.clone(), if entry.record.kind == "red" { p.danger } else { p.accent }, p))
            .child(div().flex_1().min_w_0().font_weight(FontWeight::SEMIBOLD)
                .child(text(entry.headline()).when(inline, |t| t.truncate()).when(!inline, |t| t.line_clamp(2))))
            .child(badge(entry.short_status(), color, p).flex_shrink_0());
        let footer = if inline {
            heading = heading.child(actions.flex_shrink_0());
            None
        } else {
            Some(actions)
        };
        record_hover(container, entry, p)
            .w_full()
            .min_w_0()
            .gap(if compact { rems(0.25) } else { rems(0.5) })
            .flex_shrink_0()
            .child(heading)
            .when_some(entry.visible_detail(), |item, detail| {
                item.child(text(detail.to_owned()).text_sm().line_clamp(2)
                    .when(entry.record.status == "win", |label| label.text_color(p.green).font_weight(FontWeight::SEMIBOLD)))
            })
            .when_some(entry.prize_summary(), |item, pool| {
                item.child(text(pool).text_sm().line_clamp(2))
            })
            .child(text(entry.summary()).text_xs().text_color(p.muted).line_clamp(2))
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
        row().gap_1().flex_wrap().children([
            (PendingFilter::All, "全部"),
            (PendingFilter::Unjoined, "未参与"),
            (PendingFilter::Skipped, "已跳过"),
        ].into_iter().map(|(filter, name)| {
            let selected = self.pending_filter == filter;
            Button::new(("pending-filter", filter as usize))
                .ghost()
                .small()
                .toggled(selected)
                .label(format!("{name} {}", self.panels.pending_total(filter)))
                .tooltip(match filter {
                    PendingFilter::All => "显示尚未开奖的未参与和已跳过活动。筛选不会提交参与。",
                    PendingFilter::Unjoined => "查看刚发现或仅监控的活动。已跳过的活动单独列出。",
                    PendingFilter::Skipped => "查看因资格、费用或筛选条件等原因跳过的活动。悬停记录可看详情。",
                })
                .when(selected, |button| button.bg(p.tint).text_color(p.accent))
                .on_click(cx.listener(move |ui, _, window, cx| {
                    if ui.pending_filter != filter {
                        ui.pending_filter = filter;
                        ui.record_scroll.top();
                        ui.refresh(window, cx);
                        cx.notify();
                    }
                }))
        }))
    }
    pub(super) fn remember_record_position(&mut self) {
        let entries = Self::page_entries(&self.panels, self.page, self.pending_filter).0;
        self.record_scroll.remember(|index| {
            entries.get(index).map(|row| crate::notification::RecordId::new(&row.record))
        });
    }
    fn page_entries(panels: &RecordPanels, page: Page, filter: PendingFilter) -> (&[Rc<RecordRow>], usize) {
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
            let query=&self.history_query;
            let result=&self.history_result;
            let pages=result.total.div_ceil(query.limit.max(1)).max(1);
            let page=query.page;
            let status=if self.history_error {"查询失败，请重试".to_string()}
                else if self.history_busy {"正在查询…".to_string()}
                else {format!("共 {} 条 · 中奖 {} 次 · 已知所得 {}",result.total,result.wins,crate::lottery_info::battery_value(result.battery))};
            return col().mx_5().mb_2().pr_3().flex_shrink_0().gap_2()
                .child(row().gap_2().flex_wrap()
                    .child(div().flex_1().min_w(px(155.)).child(Input::new(&self.history_search).small().prefix(icon(IconName::Search)).cleanable(true).aria_label("搜索历史记录")))
                    .child(Button::new("search-history").small().label("查询").on_click(cx.listener(|ui,_,window,cx|ui.search_history(window,cx))))
                    .child(Button::new("wins-history").small().ghost().label("只看中奖").toggled(query.wins)
                        .on_click(cx.listener(|ui,_,window,cx|{ui.history_query.wins=!ui.history_query.wins;ui.search_history(window,cx);})))
                    .child(ui_layout::view_switch("record-view-mode",self.record_view_mode(),cx,cx.listener(|ui,mode:&ViewMode,_,cx|ui.set_record_view_mode(*mode,cx)))))
                .child(row().gap_2().flex_wrap()
                    .child(text(status).text_xs().text_color(p.muted))
                    .child(Button::new("history-prev").small().ghost().ml_auto().label("上一页").disabled(page==0 || self.history_busy)
                        .on_click(cx.listener(move |ui,_,window,cx|ui.history_page(page.saturating_sub(1),window,cx))))
                    .child(text(format!("{} / {}",page+1,pages)).text_xs().text_color(p.muted))
                    .child(Button::new("history-next").small().ghost().label("下一页").disabled(page+1>=pages || self.history_busy)
                        .on_click(cx.listener(move |ui,_,window,cx|ui.history_page(page+1,window,cx)))));
        }
        let hint = match self.page {
            Page::Active => "已参与或待确认，等待开奖",
            Page::Ended => "结果未知时，请核对官方记录",
            _ => "本机保留的所有账号记录",
        };
        row().mx_5().mb_2().pr_3().flex_shrink_0().gap_2().flex_wrap()
            .when(self.page == Page::Pending, |r| r.child(self.pending_filters(p, cx)))
            .when(self.page != Page::Pending, |r| r.child(badge(format!("共 {count} 条"), p.accent, p))
                .child(text(hint).text_xs().text_color(p.muted)))
            .when(count > entries.len(), |r| r.child(text(format!("显示最近 {} 条", entries.len())).text_xs().text_color(p.muted)))
            .child(ui_layout::view_switch("record-view-mode", self.record_view_mode(), cx,
                cx.listener(|ui, mode: &ViewMode, _, cx| ui.set_record_view_mode(*mode, cx))).ml_auto())
    }

    /// 列表和卡片按可见行创建控件；计数和显示上限仍由完整的筛选结果决定。
    fn records(&mut self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let entries = Self::page_entries(&self.panels, self.page, self.pending_filter).0;
        let len = entries.len();
        let mode = self.record_view_mode();
        let scale = self.config.ui_font_size as f32 / 14.;
        let width = (self.content_width(window) - 12.).max(0.) * scale;
        #[cfg(test)]
        let width = crate::ui_scroll::TEST_WIDTH.get().map(f32::from).unwrap_or(width);
        let gap = self.config.record_card_gap as f32;
        let (columns, item_width) = if mode == ViewMode::Cards {
            ui_layout::record_grid(width, scale, gap)
        } else {
            (1, width / scale)
        };
        let height = if mode == ViewMode::Cards { 170. } else if item_width < 650. { 140. } else { 96. };
        if len == 0 {
            // 从最小化恢复时，异步查询尚未完成，保留原阅读位置直到数据返回。
            if !self.paged() || !self.history_busy {
                self.record_scroll.top();
                self.record_scroll.prepare(0, columns, px(height * scale), false);
            }
            let (title, hint) = match (self.page, self.pending_filter) {
                _ if self.paged() && self.history_error => ("读取记录失败", "请检查数据目录，点击查询重试"),
                _ if self.paged() && self.history_busy => ("正在读取记录", "正在查询本地数据库"),
                _ if self.paged() && (self.history_query.wins || !self.history_query.search.is_empty()) => ("没有匹配的记录", "请更换关键词或关闭只看中奖"),
                (Page::Pending, PendingFilter::All) => ("暂无待参与抽奖", "未参与和已跳过的活动会显示在这里，开奖后可在「已结束」查看"),
                (Page::Pending, PendingFilter::Unjoined) => ("暂无未参与抽奖", "仅监控和刚发现的活动会显示在这里"),
                (Page::Pending, PendingFilter::Skipped) => ("暂无已跳过抽奖", "被筛选条件或参与资格限制的活动会显示在这里"),
                (Page::Active, _) => ("暂无正在参与的抽奖", "已参与和等待确认的活动会在开奖前显示在这里"),
                (Page::Ended, _) => ("暂无已结束的抽奖", "到达开奖时间后，可在这里查看结果和补查进度"),
                _ => ("还没有抽奖记录", "在工作台添加直播间并启动监控，发现的活动会保存在这里"),
            };
            return col().pr_3().child(card(p).child(empty(title, hint, IconName::Gift, p)));
        }
        let rows = self.record_scroll.prepare_anchored(len, columns, px(height * scale), |key, index| {
            let matches = |row: &Rc<RecordRow>| crate::notification::RecordId::new(&row.record) == key;
            if entries.get(index).is_some_and(matches) { Some(index) } else { entries.iter().position(matches) }
        });
        let content = self.record_scroll.render(cx.processor(move |ui, index, _, cx| {
            let entries = Self::page_entries(&ui.panels, ui.page, ui.pending_filter).0;
            let range = crate::ui_scroll::row_range(index, columns, entries.len());
            div().w_full().min_w_0()
                .when(mode == ViewMode::Cards, |row| {
                    row.grid().grid_cols(columns).gap(px(gap))
                        .when(index + 1 < rows, |row| row.pb(px(gap)))
                })
                .when(mode == ViewMode::List, |row| row.flex().flex_col())
                .children(entries[range].iter().map(|entry| ui.record_item(entry, mode, item_width, p, cx)))
                .into_any_element()
        }));
        let body = div().size_full().pr_3().child(content.when(mode == ViewMode::List, |list| {
            list.bg(p.panel).border_1().border_color(p.line).rounded_xl().overflow_hidden()
        }));
        col().size_full().min_h_0().child(crate::ui_scroll::page_viewport(
            "record-viewport", "record-scrollbar", &self.record_scroll.state, body,
        ))
    }
    /// 以元数据下标关联编辑器，切换分类只改变可见项目，不重建或丢弃其他分类草稿。
    fn settings_tabs(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let group_buttons = settings::GROUPS.iter().enumerate().map(|(index, &group)| {
            let selected = group == self.setting_group;
            Button::new(("group", index))
                .small().ghost().toggled(selected)
                .label(group)
                .tooltip(match group {
                    "自动参与" => "分别设置免费天选、免费红包和自动关注。",
                    "筛选" => "按奖品关键词和开奖前剩余时间筛选活动。",
                    "资格过滤" => "跳过要求关注、勋章、等级或其他身份的活动。",
                    "监控频率" => "调整房间检查周期、请求间隔和弹幕连接数量。",
                    "开奖补查" => "设置开奖后是否主动查询结果，以及查询间隔。",
                    "系统通知" => "选择哪些事件通过 Windows 提醒，并测试通知。",
                    "日志" => "设置工作台日志的内容和条数，以及数据库日志的保留天数。",
                    "界面" => "调整窗口、主题、字体、刷新周期、历史分页和普通历史保留天数。",
                    _ => "切换分类会保留未保存的修改。",
                })
                .when(selected, |button| button.bg(p.tint).text_color(p.accent))
                .when(!selected, |button| button.text_color(p.muted))
                .on_click(cx.listener(move |ui, _, _, cx| {
                    ui.setting_group = group;
                    ui.settings_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }))
        });
        row().mx_5().mb_3().flex_shrink_0().p_1().flex_wrap().gap_1().rounded_lg()
            .bg(p.panel).border_1().border_color(p.line).children(group_buttons)
    }

    fn custom_accent_row(&self, selected: &str, narrow: bool, cx: &mut Context<Self>) -> Div {
        let custom = settings::custom_accent(selected).is_some();
        let dark = cx.theme().mode == ThemeMode::Dark;
        let value = self.accent_picker.read(cx).value().unwrap_or_else(|| picker_color(selected, dark));
        let hex = value.to_hex();
        let (accent, _, _, tint) = data::accent_colors(&hex, dark);
        row().gap_2().flex_wrap().when(!narrow, |r| r.justify_end())
            .child(Button::new("custom-accent").small().label("自定义")
                .tooltip("使用右侧颜色。点击色块可打开调色板。")
                .toggled(custom).disabled(self.exiting)
                .bg(rgb(tint)).text_color(rgb(accent))
                .when(custom, |b| b.border_color(rgb(accent)).icon(IconName::CircleCheck))
                .on_click(cx.listener(move |ui, _, _, cx| ui.select_accent(hex.clone(), cx))))
            .when(!self.exiting, |r| r.child(ColorSelect::new(&self.accent_picker)
                .small().w(rems(10.)).accessibility_label("自定义主题颜色")))
    }

    fn settings(&self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let narrow = self.content_width(window) < 640.;
        let log_page = self.setting_group == "日志";
        let draft_value = |key: &str| {
            settings::SETTINGS.iter().position(|d| d.key == key).map(|i| &self.editors[i])
        };
        let level = match draft_value("log_level") {
            Some(SettingEditor::Choice(value)) => value.as_str(),
            _ => "all",
        };
        let enabled = |key: &str| matches!(draft_value(key), Some(SettingEditor::Bool(true)));
        let mut setting_cards = settings::group_indices(self.setting_group)
            .into_iter()
            .filter(|&i| settings::SETTINGS[i].section.is_none_or(|s| s == self.log_section))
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
                                ui.dirty = true;
                                cx.notify();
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
                                        .disabled(self.exiting)
                                        .on_click(cx.listener(move |ui, _, _, cx| {
                                            ui.editors[index] = SettingEditor::Choice(value.into());
                                            ui.dirty = true;
                                            cx.notify();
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
                    SettingEditor::Text(input) => div()
                        .id(("text-help", index))
                        .tooltip(move |window, cx| Tooltip::new(help).build(window, cx))
                        .when(narrow, |d| d.w_full()).when(!narrow, |d| d.w(rems(22.)))
                        .child(
                            Textarea::new(input)
                                .aria_label(def.label)
                                .h(px(86.))
                                .disabled(self.exiting),
                        )
                        .into_any_element(),
                };
                let default = match def.kind {
                    SettingKind::Bool if def.default == "true" => "默认开启".into(),
                    SettingKind::Bool => "默认关闭".into(),
                    SettingKind::Number { min, max } => format!("整数 {min}–{max} · 默认 {}", def.default),
                    SettingKind::Text { max_chars } => format!("最多 {max_chars} 字 · 默认 {}", if def.default.is_empty() { "留空" } else { def.default }),
                    SettingKind::Choice { options } => format!("默认{}", options.iter().find(|(v, _)| *v == def.default).map_or(def.default, |(_, label)| *label)),
                };
                let error = match (&self.editors[index], def.kind) {
                    (SettingEditor::Number(input), SettingKind::Number { min, max }) if !disabled =>
                        settings::parse_number(def.label, &input.read(cx).value(), min, max).err(),
                    _ => None,
                };
                let stack = narrow && matches!(def.kind, SettingKind::Choice { .. } | SettingKind::Text { .. });
                row().id(("setting-card", index))
                    .w_full().flex_shrink_0().py_3().gap_4()
                    .when(stack, |r| r.flex_col().items_stretch().gap_2())
                    .when(def.section.is_some() || !log_page, |r| r.border_t_1().border_color(p.line))
                    .child(col().min_w_0().gap_1().when(!stack, |d| d.flex_1())
                        .child(row().flex_wrap().gap_2()
                            .child(text(def.label).font_weight(FontWeight::SEMIBOLD))
                            .child(text(default).text_xs().text_color(p.muted)))
                        .child(text(def.help).text_sm().text_color(p.muted).max_w(rems(57.)))
                        .when_some(reason, |d, note| d.child(text(note).text_xs().text_color(p.accent)))
                        .when_some(error, |d, error| d.child(row().gap_1().text_sm().text_color(p.danger)
                            .child(icon(IconName::CircleAlert)).child(text(error.to_string())))))
                    .child(editor).into_any_element()
            }).collect::<Vec<_>>();
        if log_page {
            // 级别始终可见，其余控件复用同一套编辑器、校验和草稿。
            let level_row = setting_cards.remove(0);
            let tabs = settings::LOG_SECTIONS.iter().enumerate().map(|(index, &section)| {
                Button::new(("log-section", index)).small().label(section).toggled(section == self.log_section)
                    .tooltip(match section {
                        "常规事件" => "选择要记录的监控、抽奖和勋章事件。",
                        "网络诊断" => "排查请求、排队和响应。日志详细程度需选「全部」。",
                        _ => "设置工作台日志上限、数据库日志保留天数、正文长度和自动跟随。",
                    })
                    .when(section == self.log_section, |b| b.primary())
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        ui.log_section = section;
                        ui.settings_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }))
            });
            let hint = match level {
                _ if self.log_section == "保留与显示" => "工作台日志退出后清空。数据库日志按天保留。",
                "normal" => "常规以上会隐藏网络诊断。",
                "important" => "仅重要保留警告、中奖、关注结果及已开启的参与成功提示。",
                _ => "全部按各项开关输出。",
            };
            let panel = card(p).flex_shrink_0().px_4().py_1().gap_0()
                .child(level_row)
                .child(row().flex_wrap().gap_2().py_3().children(tabs)
                    .child(div().text_sm().text_color(p.ink).child(text(hint))))
                .children(setting_cards);
            setting_cards = vec![panel.into_any_element()];
        } else {
            let panel = card(p).flex_shrink_0().px_4().py_1().gap_0()
                .child(row().py_2().gap_2().text_color(p.accent)
                    .child(icon(IconName::Settings2))
                    .child(text(self.setting_group).font_weight(FontWeight::SEMIBOLD))
                    .child(badge(format!("{} 项", setting_cards.len()), p.muted, p)))
                .children(setting_cards);
            setting_cards = vec![panel.into_any_element()];
        }
        col().w_full().gap_3()
            .when(self.setting_group == "界面", |d| d.child(self.window_presets(p, cx)))
            .children(setting_cards)
            .when(self.setting_group == "系统通知", |div| {
                div.child(
                    Button::new("test-notice")
                        .icon(IconName::Bell)
                        .label("发送测试通知")
                        .tooltip("测试使用已保存的声音和时长，显示受勿扰模式影响。点击通知返回这里。")
                        .disabled(self.preview || self.exiting)
                        .on_click(cx.listener(|ui, _, _, cx| ui.test_notice(cx))),
                )
            })
    }

    fn settings_actions(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        row().justify_between().flex_shrink_0().px_5().py_2().bg(p.panel).border_t_1().border_color(p.line)
                    .child(
                        div().flex_1().min_w_0()
                            .text_sm()
                            .text_color(if self.dirty || self.json_dirty { p.amber } else { p.muted })
                            .child(text(if self.json_dirty {
                                "请先在账号与数据中应用或重置 JSON"
                            } else if self.dirty {
                                "有未保存的修改 · 切换分类会保留输入"
                            } else {
                                "设置与已保存配置一致"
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
                                        "校验并保存所有分类的修改。监控运行时也能更新设置。"
                                    })
                                    .disabled(self.exiting || self.json_dirty)
                                    .on_click(cx.listener(|ui, _, window, cx| {
                                        ui.save_settings(window, cx)
                                    })),
                            ),
                    )
    }

    fn window_presets(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        card(p).p_3().flex_row().items_center().flex_wrap().justify_between()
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
                                .map(
                                    |(index, (label, width, height))| {
                                        Button::new(("window-preset", index))
                                            .label(label)
                                            .tooltip("填写窗口宽度和高度。应用设置后才会调整窗口。")
                                            .small()
                                            .disabled(self.exiting)
                                            .on_click(cx.listener(move |ui, _, window, cx| {
                                                for (editor, def) in
                                                    ui.editors.iter().zip(settings::SETTINGS)
                                                {
                                                    let value = match def.key {
                                                        "window_width" => width,
                                                        "window_height" => height,
                                                        _ => continue,
                                                    };
                                                    if let SettingEditor::Number(input) = editor {
                                                        input.update(cx, |input, cx| {
                                                            input.set_value(
                                                                value.to_string(),
                                                                window,
                                                                cx,
                                                            )
                                                        });
                                                    }
                                                }
                                                ui.dirty = true;
                                                cx.notify();
                                            }))
                                    },
                                ),
                            ),
                        )
    }
    fn account(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let active = self.runner.is_some() || self.medal_panel.read(cx).busy() || self.exiting;
        let heading = |name, title: &'static str| row().gap_2()
            .child(div().p_2().rounded_lg().bg(p.tint).text_color(p.accent).child(icon(name)))
            .child(text(title).font_weight(FontWeight::SEMIBOLD));
        col().w_full().gap_3().max_w(rems(72.)).mx_auto()
            .when(active, |page| page.child(row().rounded_lg().bg(p.wash(p.amber)).text_color(p.amber)
                .px_4().py_2().text_sm().child(icon(IconName::LockKeyhole))
                .child(text("暂停监控并结束勋章任务后，即可更新账号或导入配置。"))))
            .child(card(p).p_4().gap_3()
                .child(heading(IconName::UserRound, "账号凭据").flex_wrap()
                    .child(badge("Windows DPAPI 加密", p.green, p)))
                .child(div().text_sm().text_color(p.muted).child(text(if self.account.is_empty() { "开始监控时验证账号。Cookie 仅供当前 Windows 用户使用。".to_string() } else { self.account.clone() })))
                .child(Input::new(&self.cookie_input).aria_label("账号 Cookie").mask_toggle().disabled(active || self.preview))
                .child(row().justify_between().flex_wrap()
                    .child(div().text_xs().text_color(p.muted).child(text("保存成功后自动清空输入，导出配置不含 Cookie。")))
                    .child(Button::new("save-cookie").primary().icon(IconName::LockKeyhole).label("加密保存账号").disabled(active || self.preview)
                        .tooltip("替换本机保存的账号凭据，并清空勋章墙的弹幕草稿。\n请先暂停监控并结束勋章任务。")
                        .on_click(cx.listener(|ui, _, window, cx| ui.save_cookie(window, cx))))))
            .child(card(p).p_4().gap_3()
                .child(heading(IconName::FolderOpen, "配置与本地数据"))
                .child(div().text_sm().text_color(p.muted).child(text("可导入桌面配置或脚本导出的 JSON。导入会替换当前配置，请在启动前核对自动参与和自动关注开关。")))
                .child(row().gap_2().child(div().flex_1().min_w_0().child(Input::new(&self.import_input).aria_label("配置文件路径").disabled(active)))
                    .child(Button::new("browse-config").icon(IconName::FolderOpen).label("浏览").disabled(active)
                        .tooltip("选择 JSON 文件后只填写路径，点击「导入」才会应用。")
                        .on_click(cx.listener(|ui, _, window, cx| ui.browse_config(window, cx))))
                    .child(Button::new("import-config").primary().icon(IconName::Upload).label("导入").disabled(active)
                        .tooltip("用文件替换当前配置。脚本会导入已启用房间、参与、筛选、通知、日志和轮询设置，仍只参与免费活动。\n请先暂停监控、结束勋章任务并处理未保存的修改。")
                        .on_click(cx.listener(|ui, _, window, cx| {
                            let path = ui.import_input.read(cx).value().to_string();
                            ui.import_path(Path::new(path.trim()), window, cx);
                        }))))
                .child(row().flex_wrap().pt_3().border_t_1().border_color(p.line).child(Button::new("export-config").icon(IconName::Download).label("导出已保存配置").disabled(self.preview || self.exiting)
                        .tooltip("覆盖数据目录中的 export-config.json。\n只导出已保存的配置，不含账号凭据、草稿或抽奖记录。")
                        .on_click(cx.listener(|ui, _, _, cx| ui.export(cx))))
                    .child(Button::new("backup-data").icon(IconName::Download).label(if self.backup_busy {"备份中…"}else{"备份数据库"}).disabled(self.preview || self.exiting || self.backup_busy)
                        .tooltip("将记录和勋章等保存到数据目录的 backups 文件夹。备份不含登录凭据和设置。")
                        .on_click(cx.listener(|ui,_,_,cx|ui.backup_database(cx))))
                    .child(Button::new("open-data").icon(IconName::FolderOpen).label("打开数据目录").disabled(self.preview || self.exiting)
                        .tooltip("在资源管理器中查看配置、导出文件和本地记录。请勿分享整个目录。")
                        .on_click(cx.listener(|ui, _, _, cx| ui.open_data(cx))))))
            .child(card(p).p_4().gap_3()
                .child(row().justify_between().flex_wrap().child(heading(IconName::Settings2, "高级 JSON 编辑器")
                    .when(self.json_dirty, |r| r.child(badge("未应用", p.amber, p))))
                    .child(Button::new("expand-json").ghost().icon(if self.json_expanded { IconName::ChevronUp } else { IconName::ChevronDown })
                        .aria_expanded(self.json_expanded)
                        .tooltip(if self.json_expanded { "收起编辑器并保留草稿，修改尚未应用。" } else { "查看或编辑完整配置。应用前请先处理偏好设置中的修改。" })
                        .label(if self.json_expanded { "收起" } else { "展开" }).on_click(cx.listener(|ui, _, _, cx| { ui.json_expanded = !ui.json_expanded; cx.notify(); }))))
                .when(self.json_expanded, |container| container
                    .child(row().justify_between().flex_wrap()
                        .child(div().text_xs().text_color(p.accent).child(text(if self.json_dirty { "JSON 有未应用修改" } else { "JSON 与已保存配置一致" })))
                        .child(Button::new("reset-json").ghost().label("重置为已保存配置").disabled(self.exiting)
                            .tooltip("丢弃 JSON 草稿，重新载入当前生效的配置。保留偏好设置草稿。")
                            .on_click(cx.listener(|ui, _, window, cx| { ui.sync_json(window, cx); cx.notify(); }))))
                    .child(div().text_sm().text_color(if self.dirty { p.amber } else { p.muted }).child(text(if self.dirty {
                        "偏好设置有未保存修改，请先保存或放弃修改。"
                    } else { "应用后将替换配置、同步偏好设置并立即更新监控中的房间列表。" })))
                    .child(Textarea::new(&self.json_input).aria_label("配置 JSON").h(px(300.)).disabled(self.exiting))
                    .child(Button::new("save-json").primary().icon(IconName::Save).label("校验并应用 JSON").disabled(self.exiting)
                        .tooltip(if self.dirty { "请先保存或放弃偏好设置中的修改。" } else { "校验通过后替换配置并同步表单。正在监控的房间列表也会更新。" })
                        .on_click(cx.listener(|ui, _, window, cx| ui.save_json(window, cx))))))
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
                let Some(panel) = DashboardPanel::shortcut(&key.key, key.modifiers, ui.expanded_panel) else {
                    return;
                };
                if ui.page == Page::Dashboard && !window.has_active_dialog(cx) {
                    cx.stop_propagation();
                    window.prevent_default();
                    if !event.is_held {
                        ui.toggle_panel(panel, window, cx);
                    }
                }
            }))
            .child(self.title_bar(p));
        if self.page == Page::Dashboard && self.expanded_panel == Some(DashboardPanel::Logs) {
            return root.child(self.log_panel(p, cx).flex_1().min_h_0()).into_any_element();
        }
        let body = match self.page {
            Page::Dashboard if self.expanded_panel == Some(DashboardPanel::Rooms) => {
                return root.child(self.dashboard(p, window, cx)).into_any_element();
            }
            Page::Dashboard => self.dashboard(p, window, cx),
            Page::Pending | Page::Active | Page::Ended | Page::History => self.records(p, window, cx),
            Page::Account => self.account(p, cx),
            Page::Settings => self.settings(p, window, cx),
            Page::Medals => col().h_full().min_h_0().child(self.medal_panel.clone()),
        };
        // 虚拟列表自行管理滚动，只有普通表单需要外层滚动视口。
        let scroll = match self.page {
            Page::Settings => Some(&self.settings_scroll),
            Page::Account => Some(&self.account_scroll),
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
                div.overflow_y_scroll().track_scroll(scroll)
            })
            .child(body.when(scroll.is_some(), |div| div.flex_shrink_0()));
        let page_content = if let Some(scroll) = scroll {
            crate::ui_scroll::page_viewport(
                ("page-viewport", self.page as usize),
                ("page-scrollbar", self.page as usize),
                scroll,
                page_content,
            )
            .into_any_element()
        } else {
            page_content.into_any_element()
        };
        root
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .gap_0()
                    .child(self.sidebar(p, short, cx))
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
                                    .child(self.header(p, cx)),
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
                            .when(matches!(self.page, Page::Pending | Page::Active | Page::Ended | Page::History),
                                |d| d.child(self.record_toolbar(p, cx)))
                            .when(self.page == Page::Settings, |d| d.child(self.settings_tabs(p, cx)))
                            .child(page_content)
                            .when(self.page == Page::Settings, |d| d.child(self.settings_actions(p, cx)))
                            .when_some(self.footer.current.as_ref(), |page, feedback| {
                                let error = feedback.is_error();
                                page.child(row()
                                    .id("footer-bar")
                                    .on_hover(cx.listener(|ui, hovered: &bool, _, _| {
                                        ui.footer.hover(*hovered, Instant::now());
                                    }))
                                    .h(rems(2.125))
                                    .flex_shrink_0()
                                    .px_5()
                                    .border_t_1()
                                    .border_color(p.line)
                                    .bg(p.panel)
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_color(if error { p.danger } else { p.accent })
                                            .child(icon(if error {
                                                IconName::CircleAlert
                                            } else {
                                                IconName::CircleCheck
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("footer-feedback")
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(if error { p.danger } else { p.ink })
                                            .child(text(feedback.message.replace(['\r', '\n'], " ")))
                                            .tooltip({
                                                let message = feedback.message.clone();
                                                move |window, cx| {
                                                    gpui_kit::component::tooltip::Tooltip::new(message.clone())
                                                        .build(window, cx)
                                                }
                                            }),
                                    ))
                            }),
                    ),
            )
            .into_any_element()
    }
}
