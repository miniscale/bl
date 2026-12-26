//! 工具页只消费有界内存快照。翻页、切换面板及窗口恢复均不触发联网。
use super::view::{row, text, tool_title};
use super::*;
use crate::model::{ConnectionHealth, RoomConnection};
use crate::ui_layout::Palette;

const PAGE_SIZE: usize = 20;

#[derive(Default)]
pub(super) struct Connections {
    page: usize,
    seen: Option<(u64, bool)>,
}

fn page_range(page: usize, count: usize) -> (usize, usize, std::ops::Range<usize>) {
    let pages = count.div_ceil(PAGE_SIZE);
    let page = page.min(pages.saturating_sub(1));
    let start = page * PAGE_SIZE;
    (
        page,
        pages,
        start..count.min(start.saturating_add(PAGE_SIZE)),
    )
}

fn current(view: &View) -> Option<&ConnectionHealth> {
    (view.connections.account_generation == view.account_generation).then_some(&view.connections)
}

fn stamp(at: Option<u64>) -> String {
    let value = crate::model::local_timestamp(at);
    if value.is_empty() {
        "—".into()
    } else {
        value
    }
}

fn connection_row(
    source: u64,
    stats: RoomConnection,
    status: &'static str,
    running: bool,
    p: Palette,
) -> Div {
    let label = if stats.id == 0 || source == stats.id {
        format!("房间 {source}")
    } else {
        format!("房间 {source} → {}", stats.id)
    };
    let color = match status {
        "已连接" => p.green,
        "状态重试" | "重连退避" => p.danger,
        _ => p.muted,
    };
    let mut header = row()
        .flex_wrap()
        .child(text(label))
        .child(text(status).text_color(color))
        .child(text(format!(
            "断线 {} 次 · 建连失败 {} 次",
            stats.disconnects, stats.failures
        )));
    if let Some(at) = stats.retry_at.filter(|_| running) {
        header = header.child(text(format!("最早重试 {}", stamp(Some(at)))).text_color(p.muted));
    }
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap_1()
        .p_3()
        .rounded_lg()
        .bg(p.soft)
        .flex_shrink_0()
        .child(header)
        .child(
            row()
                .flex_wrap()
                .text_xs()
                .text_color(p.muted)
                .child(text(format!("最后消息 {}", stamp(stats.last_message))))
                .child(text(format!(
                    "最后心跳回复 {}",
                    stamp(stats.last_heartbeat)
                )))
                .child(text(format!("最近连接 {}", stamp(stats.last_open)))),
        )
}

impl LotteryApp {
    pub(super) fn tick_connections(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Tools || self.tools_tab != 4 || self.ui_suspended || self.exiting {
            return;
        }
        let revision = {
            let view = self.shared.lock().unwrap();
            (view.connections_revision, view.running)
        };
        if self.connections.seen != Some(revision) {
            self.connections.seen = Some(revision);
            cx.notify();
        }
    }

    pub(super) fn connections_view(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let total = self.config.rooms.len();
        let (page, pages, range) = page_range(self.connections.page, total);
        self.connections.page = page;
        // 持锁期间只取当前页所需的 Copy 字段，时间格式化和 GPUI 构建留到锁外。
        let (running, network, blocked, connected, disconnects, failures, checks, last, rows) = {
            let view = self.shared.lock().unwrap();
            let empty = ConnectionHealth::default();
            let health = current(&view).unwrap_or(&empty);
            let rows = self.config.rooms[range]
                .iter()
                .map(|&source| {
                    let stats = health.rooms.get(&source).copied().unwrap_or_default();
                    (source, stats)
                })
                .collect::<Vec<_>>();
            (
                view.running && !self.stopping && self.runner.is_some(),
                health.network,
                health.blocked,
                health.connected,
                health.disconnects,
                health.failures,
                health.recoveries,
                health.last_check,
                rows,
            )
        };
        let mode = if self.preview {
            "示例预览 · 不联网"
        } else if self.stopping {
            "正在停止"
        } else if !running && self.runner.is_some() {
            "等待监控启动"
        } else if !running {
            "监控未运行"
        } else if let Some(reason) = blocked {
            reason
        } else if network == Some(true) {
            "本机网络已连接"
        } else {
            "监控中 · 本机网络提示不可用"
        };
        let mut content = div().flex().flex_col().w_full().gap_3()
            .child(row().flex_wrap().child(tool_title("连接健康中心")).child(text(mode).text_sm().text_color(p.muted)))
            .child(text(format!("{total} 个房间 · 已连接 {} / {} · 断线 {disconnects} 次 · 建连失败 {failures} 次 · 恢复检查 {checks} 次",
                if running { connected } else { 0 }, self.config.websocket_limit)))
            .child(text("统计仅保留最近一轮监控。短号与原房间共享连接；主动停止不算断线。最后消息含认证和心跳回复，均为本机时间。")
                .text_xs().text_color(p.muted));
        if let Some((at, reason)) = last {
            content = content.child(
                text(format!("最近恢复检查：{} · {reason}", stamp(Some(at)))).text_color(p.muted),
            );
        }
        if total == 0 {
            return content.child(text("尚未添加房间。请先在工作台添加要监控的直播间。"));
        }
        if pages > 1 {
            content = content.child(
                row()
                    .flex_wrap()
                    .child(
                        Button::new("connections-prev")
                            .small()
                            .label("上一页")
                            .disabled(page == 0)
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.connections.page = ui.connections.page.saturating_sub(1);
                                ui.tools_scroll.set_offset(Default::default());
                                cx.notify();
                            })),
                    )
                    .child(text(format!("第 {} / {pages} 页", page + 1)))
                    .child(
                        Button::new("connections-next")
                            .small()
                            .label("下一页")
                            .disabled(page + 1 == pages)
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                ui.connections.page = (ui.connections.page + 1).min(pages - 1);
                                ui.tools_scroll.set_offset(Default::default());
                                cx.notify();
                            })),
                    ),
            );
        }
        for (source, stats) in rows {
            let status = if !running {
                mode
            } else if stats.state.is_empty() {
                "待查状态"
            } else {
                stats.state
            };
            content = content.child(
                connection_row(source, stats, status, running, p)
                    .id(("connection-room", source as usize)),
            );
        }
        content
    }
}

#[cfg(test)]
mod tests {
    use super::{current, page_range, View};
    #[test]
    fn pagination_clamps_on_removal_and_never_renders_more_than_one_page() {
        assert_eq!(page_range(usize::MAX, 0), (0, 0, 0..0));
        assert_eq!(page_range(3, 21), (1, 2, 20..21));
        assert_eq!(page_range(1, 20), (0, 1, 0..20));
        assert_eq!(page_range(49, 1000), (49, 50, 980..1000));
    }
    #[test]
    fn switching_accounts_hides_previous_session() {
        let mut view = View::default();
        view.connections.disconnects = 7;
        assert_eq!(current(&view).unwrap().disconnects, 7);
        view.account_generation += 1;
        assert!(current(&view).is_none());
    }
}
