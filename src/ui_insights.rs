//! 工具页的本机主库快照。只响应显式查询，不在渲染或定时刷新中读库。
use super::view::{row, text, tool_title};
use super::*;
use crate::{
    model::{local_timestamp, now},
    record::PRUNABLE_STATUSES,
    ui_layout::Palette,
};
use rusqlite::Connection;

const PAGE_SIZE: usize = 20;

#[derive(Default)]
pub(super) struct Insights {
    scroll: ScrollHandle,
    page: usize,
    loading: bool,
    report: Option<Result<Report, String>>,
}

impl Insights {
    pub(super) fn release_idle_report(&mut self) -> bool {
        if !self.loading && matches!(&self.report, Some(Ok(_))) {
            *self = Self::default();
            return true;
        }
        false
    }
}

struct Report {
    at: String,
    days: u64,
    rooms: Vec<Activity>,
    space: Space,
}

#[derive(Debug, PartialEq)]
struct Activity {
    room: String,
    starts: u64,
    events: u64,
    joined: u64,
    wins: u64,
    last: u64,
}

struct Space {
    logical: u64,
    reusable: u64,
    journal: String,
    check: bool,
    retention: [u64; 2],
    history: (u64, u64),
    logs: u64,
    medals: u64,
}

fn cutoff(at: u64, days: u64) -> i64 {
    at.saturating_sub(days.saturating_mul(86400))
        .min(i64::MAX as u64) as i64
}

fn activity(db: &Connection, at: u64, days: u64) -> Result<Vec<Activity>> {
    // 先按活动键合并多账号，再合并开播记录，避免两张明细表相乘。旧库不推算开播历史。
    let has_streams: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='stream_events')",
        [],
        |r| r.get(0),
    )?;
    let streams = if has_streams {
        "SELECT room, count(*), 0, 0, 0, max(observed_at) FROM stream_events
         WHERE live=1 AND observed_at BETWEEN ?1 AND ?2 GROUP BY room"
    } else {
        "SELECT '', 0, 0, 0, 0, 0 WHERE 0"
    };
    let mut stmt = db.prepare(&format!(
        "WITH entries(room, starts, events, joined, wins, latest) AS (
            SELECT room, 0, 1, sum(status IN ('joined','win','lose')), sum(status='win'), max(updated)
            FROM lottery_records WHERE updated BETWEEN ?1 AND ?2 GROUP BY room, kind, lot
            UNION ALL {streams}
         ) SELECT room, sum(starts), sum(events), sum(joined), sum(wins), max(latest)
           FROM entries GROUP BY room ORDER BY 3 DESC, 2 DESC, 6 DESC, room"
    ))?;
    let rows = stmt.query_map([cutoff(at, days), cutoff(at, 0)], |r| {
        Ok(Activity {
            room: r.get(0)?,
            starts: r.get(1)?,
            events: r.get(2)?,
            joined: r.get(3)?,
            wins: r.get(4)?,
            last: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn space(db: &Connection, at: u64, retention: [u64; 2]) -> Result<Space> {
    let page: u64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let pages: u64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let free: u64 = db.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    // 与 database::maintenance 同口径；不把索引、同步关联项或删除后新建的抑制记录算成收益。
    let history = if retention[0] == 0 {
        (0, 0)
    } else {
        db.query_row(
            &format!(
                "SELECT count(*), coalesce(sum(length(CAST(payload AS BLOB))),0)
             FROM lottery_records WHERE updated<?1 AND ends>0 AND ends<?1 AND status IN ('{}')",
                PRUNABLE_STATUSES.join("','")
            ),
            [cutoff(at, retention[0])],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    };
    let (logs, medals) = if retention[1] == 0 {
        (0, 0)
    } else {
        db.query_row(
            "SELECT (SELECT count(*) FROM operation_logs WHERE at<?1),
                             (SELECT count(*) FROM medal_tasks WHERE at<?1)",
            [cutoff(at, retention[1])],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    };
    Ok(Space {
        logical: pages.saturating_mul(page),
        reusable: free.saturating_mul(page),
        journal: db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?,
        check: db.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))? == "ok",
        retention,
        history,
        logs,
        medals,
    })
}

fn load(days: u64, retention: [u64; 2]) -> Result<Report> {
    let mut db = crate::database::read_only(&store::dir())?;
    let tx = db.transaction()?;
    let at = now();
    let report = Report {
        at: local_timestamp(Some(at)),
        days,
        rooms: activity(&tx, at, days)?,
        space: space(&tx, at, retention)?,
    };
    tx.commit()?;
    Ok(report)
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1048576 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{:.2} MiB", bytes as f64 / 1048576.)
    }
}

fn policy(days: u64) -> String {
    if days == 0 {
        "停用".into()
    } else {
        format!("{days} 天")
    }
}

fn maintenance(s: &Space, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .flex_shrink_0()
        .p_3()
        .rounded_lg()
        .bg(p.soft)
        .child(
            row()
                .flex_wrap()
                .child(text("数据库维护 · 只读分析"))
                .child(
                    text(if s.check {
                        "快速检查通过"
                    } else {
                        "快速检查异常，请核对备份"
                    })
                    .text_color(if s.check { p.green } else { p.danger }),
                ),
        )
        .child(text(format!(
            "主库逻辑大小 {} · 空闲页可复用 {} · 日志模式 {}",
            size(s.logical),
            size(s.reusable),
            s.journal
        )))
        .child(text(format!(
            "历史保留：{} · 到期 {} 条 · 可清理的记录正文约 {}",
            policy(s.retention[0]),
            s.history.0,
            size(s.history.1)
        )))
        .child(text(format!(
            "操作日志保留：{} · 到期操作 {} 条、勋章任务 {} 条",
            policy(s.retention[1]),
            s.logs,
            s.medals
        )))
        .child(
            text("不含旁路文件。空闲页已在库内，正文大小不等于可释放的磁盘空间。本页不执行清理。")
                .text_xs()
                .text_color(p.muted),
        )
}

impl LotteryApp {
    fn query_insights(&mut self, days: u64, cx: &mut Context<Self>) {
        if self.page != Page::Tools || self.tools_tab != 2 || self.insights.loading {
            return;
        }
        let Some(lease) = self.begin_data_read(cx, self.ui_suspended) else {
            return;
        };
        let retention = [
            self.config.history_retention_days,
            self.config.db_log_retention_days,
        ];
        self.insights.loading = true;
        self.insights.report = None;
        self.insights.page = 0;
        self.insights.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let result = load(days, retention).map_err(|e| format!("读取主库失败，请重试：{e}"));
            (result, lease)
        });
        cx.spawn(async move |weak, cx| {
            let (result, _lease) = task.await;
            let _ = weak.update(cx, |ui, cx| {
                ui.insights.loading = false;
                if ui.page == Page::Tools && ui.tools_tab == 2 && !ui.ui_suspended && !ui.exiting {
                    ui.insights.report = Some(result);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn insights_view(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let disabled = self.preview
            || self.insights.loading
            || self.data_directory_gate(cx).restore_pending_or_busy();
        let mut actions = row().flex_wrap().child(tool_title("房间活跃度与数据库维护"));
        for (id, days) in [("insights-week", 7), ("insights-month", 30)] {
            actions = actions.child(
                Button::new(id)
                    .small()
                    .label(format!("分析近 {days} 天"))
                    .disabled(disabled)
                    .on_click(cx.listener(move |ui, _, _, cx| ui.query_insights(days, cx))),
            );
        }
        let mut content = div().flex().flex_col().gap_3();
        if self.preview {
            content = content.child(text("预览模式不读取本机数据库。"));
        } else if self.insights.loading {
            content = content.child(text("正在后台统计房间并检查主库…"));
        } else if disabled {
            content = content.child(text("数据库恢复期间暂停分析。"));
        } else {
            match &self.insights.report {
                None => {
                    content = content.child(text("选择统计周期开始只读分析。再次点击可刷新快照。"))
                }
                Some(Err(e)) => content = content.child(text(e.clone()).text_color(p.danger)),
                Some(Ok(report)) => {
                    let n = report.rooms.len();
                    let page = self.insights.page;
                    let pages = n.div_ceil(PAGE_SIZE);
                    content = content.child(text(format!("快照 {} · 近 {} 天 · 本机所有账号 · {} 个房间",
                        report.at, report.days, n)).text_color(p.muted))
                        .child(maintenance(&report.space, p))
                        .child(text("开播仅计本机观测；活动按最后更新筛选，按房间、类型和活动编号去重。参与按账号计，仅含已参与、中奖和未中奖。最近时间取开播或活动更新的较晚者。")
                            .text_xs().text_color(p.muted).flex_shrink_0());
                    if n == 0 {
                        content = content.child(text("此时段没有开播或活动记录。"));
                    }
                    if pages > 1 {
                        content = content.child(
                            row()
                                .flex_shrink_0()
                                .child(
                                    Button::new("insights-prev")
                                        .small()
                                        .label("上一页")
                                        .disabled(page == 0)
                                        .on_click(cx.listener(|ui, _, _, cx| {
                                            ui.insights.page = ui.insights.page.saturating_sub(1);
                                            cx.notify();
                                        })),
                                )
                                .child(text(format!("{} / {pages}", page + 1)))
                                .child(
                                    Button::new("insights-next")
                                        .small()
                                        .label("下一页")
                                        .disabled(page + 1 >= pages)
                                        .on_click(cx.listener(move |ui, _, _, cx| {
                                            ui.insights.page =
                                                (ui.insights.page + 1).min(pages - 1);
                                            cx.notify();
                                        })),
                                ),
                        );
                    }
                    for a in report.rooms.iter().skip(page * PAGE_SIZE).take(PAGE_SIZE) {
                        content = content.child(
                            row()
                                .id(format!("insight-room-{}", a.room))
                                .flex_wrap()
                                .flex_shrink_0()
                                .pb_2()
                                .border_b_1()
                                .border_color(p.line)
                                .child(text(format!("房间 {}", a.room)).text_color(p.accent))
                                .child(text(format!(
                                    "开播 {} · 活动 {} · 参与 {} · 中奖 {}",
                                    a.starts, a.events, a.joined, a.wins
                                )))
                                .child(
                                    text(format!("最近 {}", local_timestamp(Some(a.last))))
                                        .text_xs()
                                        .text_color(p.muted),
                                ),
                        );
                    }
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .text_sm()
            .text_color(p.ink)
            .child(actions.flex_shrink_0())
            .child(crate::ui_scroll::scroll_area(
                "insights-scroll",
                &self.insights.scroll,
                content,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::{Connection, Result, Activity, activity, space};

    fn fixture() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE lottery_records(room TEXT,kind TEXT,lot TEXT,updated INTEGER,ends INTEGER,status TEXT,payload TEXT);
            INSERT INTO lottery_records VALUES ('1','a','1',100,100,'win','{}'),
            ('1','a','1',101,101,'lose','{}'),('1','b','1',100,100,'uncertain','{}'),
            ('2','a','2',99,99,'joined','{}'),('3','a','3',86501,0,'found','{}');
            CREATE TABLE operation_logs(at INTEGER); INSERT INTO operation_logs VALUES(99),(100);
            CREATE TABLE medal_tasks(at INTEGER); INSERT INTO medal_tasks VALUES(80);")?;
        Ok(db)
    }

    #[test]
    fn distinct_activities_and_account_counts_do_not_multiply_by_streams() -> Result<()> {
        let db = fixture()?;
        assert_eq!(activity(&db, 86500, 1)?[0].starts, 0);
        db.execute_batch("CREATE TABLE stream_events(room TEXT,live INTEGER,observed_at INTEGER);
            INSERT INTO stream_events VALUES ('1',1,100),('1',0,102),('1',1,103),('4',1,104),('5',1,99);")?;
        let rows = activity(&db, 86500, 1)?;
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            Activity {
                room: "1".into(),
                starts: 2,
                events: 2,
                joined: 2,
                wins: 1,
                last: 103
            }
        );
        assert_eq!(rows[1].room, "4");
        Ok(())
    }

    #[test]
    fn preview_respects_both_boundaries_and_never_writes() -> Result<()> {
        let db = fixture()?;
        db.execute_batch(
            "INSERT INTO lottery_records VALUES ('1','a','4',99,99,'lose','汉'),
            ('1','a','5',99,100,'lose','{}'),('1','a','6',100,99,'lose','{}'),
            ('1','a','7',99,0,'ended','{}'),('1','a','8',99,99,'win','{}'); PRAGMA query_only=ON;",
        )?;
        let s = space(&db, 86500, [1, 1])?;
        assert_eq!((s.history, s.logs, s.medals), ((1, 3), 1, 1));
        assert!(s.check && s.logical >= s.reusable);
        let off = space(&db, 86500, [0, 0])?;
        assert_eq!((off.history, off.logs, off.medals), ((0, 0), 0, 0));
        Ok(())
    }
}
