//! 读取账本里的中奖记录并单独保存本机跟进信息，不改中奖结果。每个弹窗独立维护分页、草稿和任务状态。
use super::{badge, col, dialog_scroll_area, empty, row, text, LotteryApp};
use crate::database::claims::{self as db, Claim, ClaimPage, Entry, Stage, PAGE_SIZE};
use crate::ledger::Record;
use crate::store;
use crate::ui::{data_reads, feature_host::ClaimsHost};
use crate::ui_layout::Palette;
use anyhow::Result;
use gpui_kit::{
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        input::{Input, InputState},
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    },
    prelude::*,
    *,
};
use std::{cell::RefCell, rc::Rc};

fn label(stage: Option<Stage>) -> &'static str {
    match stage {
        None => "全部",
        Some(Stage::Pending) => "待处理",
        Some(Stage::Waiting) => "待收货",
        Some(Stage::Done) => "已处理",
        Some(Stage::Ignored) => "已忽略",
    }
}

// original 是重新读取的版本基线，保存时用于检测并发修改；stage/note 是尚未提交的独立草稿。
// 保留同一输入实体让失败重试不丢文本和光标，不把列表快照当作可直接覆盖数据库的授权。
struct Editor {
    original: Entry,
    stage: Stage,
    note: Entity<InputState>,
    scroll: ScrollHandle,
}

impl Editor {
    fn new(original: Entry, window: &mut Window, cx: &mut App) -> Self {
        let stage = original.claim.stage;
        let note = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("可记录联系进度或到账情况")
                .default_value(original.claim.note.clone())
        });
        Self {
            original,
            stage,
            note,
            scroll: ScrollHandle::new(),
        }
    }
}

// 后台统一返回列表或单条结果，输入实体必须在窗口线程收到单条结果后再创建。
enum Loaded {
    List(ClaimPage),
    One(Box<Entry>),
}

// 弹窗独立拥有此状态，主窗口只记录跨窗口的 claim_saving；busy 串行化该弹窗的读取和保存。
#[derive(Default)]
struct Panel {
    // 从详情进入时只展示当前记录。从列表进入则保留原页和滚动位置供取消时返回。
    direct: bool,
    selected: Option<Record>,
    filter: Option<Stage>,
    page: usize,
    list: Option<ClaimPage>,
    scroll: ScrollHandle,
    editor: Option<Editor>,
    discard_warning: bool,
    busy: bool,
    error: Option<String>,
    saved: bool,
}

impl Panel {
    // Esc 和取消按钮只退出当前编辑层；只有详情直达时才关闭整个跟进弹窗。
    fn cancel_edit(&mut self) -> bool {
        if self.busy {
            return false;
        }
        if self.direct {
            return true;
        }
        self.editor = None;
        self.discard_warning = false;
        self.selected = None;
        self.error = None;
        false
    }

    fn select_row(&mut self, index: usize, seq: i64) -> bool {
        if self.busy || self.editor.is_some() || self.selected.is_some() {
            return false;
        }
        // 切页后同一位置可能已换成另一个账号的同场记录，旧按钮事件不得选中它。
        let Some(entry) = self.list.as_ref().and_then(|list| list.rows.get(index)) else {
            return false;
        };
        if entry.seq != seq {
            return false;
        }
        self.selected = Some(entry.record.clone());
        true
    }

    fn show_loading(&self) -> bool {
        self.busy && (self.selected.is_some() || self.list.is_none())
    }

    fn begin_load(&mut self, filter: Option<Stage>, page: usize, saved: bool) {
        self.busy = true;
        self.error = None;
        if self.selected.is_none() {
            if self.filter == filter && self.page != page && self.list.is_some() {
                return; // 同一列表翻页：保留页码、已保存提示与滚动位置，直至新页返回。
            }
            self.list = None;
            self.filter = filter;
            self.page = page;
            self.scroll.set_offset(Default::default());
        }
        self.saved = saved;
    }

    // 成功后丢弃编辑基线；列表入口要求按原筛选和页码重新查询，直接入口保留记录身份供继续编辑。
    // 返回值只表示是否需刷新列表，失败时必须留住原草稿而不是重读覆盖。
    fn finish_save(&mut self, result: Result<()>) -> Option<(Option<Stage>, usize)> {
        self.busy = false;
        self.discard_warning = false;
        match result {
            Err(err) => {
                // 失败时保留原始版本、所选进度和输入实体，重试仍需检查并发修改。
                self.error = Some(format!("保存失败，草稿已保留。{err}"));
                None
            }
            Ok(()) => {
                self.editor = None;
                self.error = None;
                self.saved = true;
                if self.direct {
                    return None;
                }
                self.selected = None;
                Some((self.filter, self.page))
            }
        }
    }
}

type Handle = Rc<RefCell<Panel>>;

// 首次打开由 host 在准入后传入读取租约；Panel/Editor 仍由弹窗独立持有。
pub(in crate::ui) fn open(
    direct: Option<Record>,
    host: ClaimsHost,
    lease: data_reads::Lease,
    window: &mut Window,
    cx: &mut Context<LotteryApp>,
) {
    let state = Rc::new(RefCell::new(Panel {
        direct: direct.is_some(),
        selected: direct,
        ..Default::default()
    }));
    start_load(&state, None, 0, false, lease, window, cx);
    window.open_dialog(cx, move |dialog, window, cx| {
        let p = Palette::new(cx);
        let panel = state.borrow();
        let max_height = window.viewport_size().height * 0.54;
        let dialog = dialog
            .title("天选中奖跟进")
            .width((cx.theme().font_size * 46.).min(window.viewport_size().width * 0.92));
        if let Some(editor) = &panel.editor {
            let cancel = state.clone();
            return dialog
                .close_button(false)
                .keyboard(!panel.busy)
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, w, cx| {
                    let mut panel = cancel.borrow_mut();
                    if panel.busy {
                        return false;
                    }
                    let Some(editor) = &panel.editor else {
                        return false;
                    };
                    if editor.stage != editor.original.claim.stage
                        || editor.note.read(cx).value().as_str() != editor.original.claim.note
                    {
                        panel.discard_warning = true;
                        w.refresh();
                        return false;
                    }
                    let close = panel.cancel_edit();
                    if !close {
                        w.refresh();
                    }
                    close
                })
                .overlay_closable(false)
                .child(dialog_scroll_area(
                    "claim-editor",
                    &editor.scroll,
                    max_height,
                    editor_body(&state, editor, panel.busy, p),
                ))
                .when_some(panel.error.clone(), |d, msg| {
                    d.child(text(msg).text_sm().text_color(p.danger))
                })
                .when(panel.discard_warning && !panel.busy, |d| {
                    d.child(text("有未保存的更改。请保存，或点击「取消编辑」放弃更改。").text_sm())
                })
                .footer(editor_footer(&state, &panel, host.clone()));
        }
        let mut body = col().text_sm().gap_2().pr_3();
        if panel.saved {
            body = body.child(text("跟进已保存到本机").text_color(p.green));
        }
        if let Some(message) = &panel.error {
            body = body.child(text(message.clone()).text_color(p.danger));
        } else if panel.show_loading() {
            body = body.child(text("正在读取中奖记录…").text_color(p.muted));
        } else if let Some(list) = &panel.list {
            if list.rows.is_empty() {
                body = body.child(empty(
                    "暂无匹配的中奖记录",
                    if panel.filter.is_some() {
                        "可切换到「全部」查看其他状态。"
                    } else {
                        "这里只显示已确认中奖的天选记录，红包无需跟进。"
                    },
                    IconName::Trophy,
                    p,
                ));
            }
            for (index, entry) in list.rows.iter().enumerate() {
                body = body.child(claim_row(&state, index, entry, p, host.clone()));
            }
        }
        dialog
            .when(panel.selected.is_none(), |d| {
                d.child(filters(&state, &panel, host.clone()))
            })
            .child(dialog_scroll_area(
                "claims-list",
                &panel.scroll,
                max_height,
                body,
            ))
            .footer(list_footer(&state, &panel, p, host.clone()))
    });
}

// 单个弹窗一次只受理一个请求。弱引用防止已关闭弹窗的结果影响下一次打开。
// 同筛选翻页时保留旧快照；其他列表查询清页回顶部。单条读取保留原页供取消时返回。
// 数据库可能夹紧页码，必须接受返回页号，不能继续显示请求中已不存在的末页。
fn load(
    state: &Handle,
    host: &ClaimsHost,
    filter: Option<Stage>,
    page: usize,
    saved: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if state.borrow().busy || state.borrow().editor.is_some() {
        return;
    }
    let lease = host.begin_read(cx);
    let Some(lease) = lease else {
        return;
    };
    start_load(state, filter, page, saved, lease, window, cx);
}

// 租约先于 Loading 与旧页清理取得；后台查询的连接在函数返回时释放，随后才归还租约。
fn start_load(
    state: &Handle,
    filter: Option<Stage>,
    page: usize,
    saved: bool,
    lease: data_reads::Lease,
    window: &mut Window,
    cx: &mut App,
) {
    let mut panel = state.borrow_mut();
    if panel.busy || panel.editor.is_some() {
        return;
    }
    panel.begin_load(filter, page, saved);
    let selected = panel.selected.clone();
    let show_loading = panel.show_loading();
    drop(panel);
    if show_loading {
        window.refresh();
    }
    let target = Rc::downgrade(state);
    let task = cx.background_executor().spawn(async move {
        let result = match selected {
            Some(record) => db::single(&store::dir(), &record)
                .map(Box::new)
                .map(Loaded::One),
            None => db::list(&store::dir(), filter, page).map(Loaded::List),
        };
        drop(lease);
        result
    });
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            let Some(state) = target.upgrade() else {
                return;
            };
            let _ = cx.update(|window, cx| {
                let mut panel = state.borrow_mut();
                panel.busy = false;
                panel.saved = saved;
                if panel.selected.is_none() {
                    panel.scroll.set_offset(Default::default());
                }
                match result {
                    Ok(Loaded::List(list)) => {
                        panel.page = list.page;
                        panel.list = Some(list);
                    }
                    Ok(Loaded::One(entry)) => panel.editor = Some(Editor::new(*entry, window, cx)),
                    Err(err) => {
                        if panel.selected.is_none() {
                            panel.list = None;
                            panel.page = page;
                        }
                        panel.error = Some(format!("读取失败，请重试。{err}"));
                    }
                }
                window.refresh();
            });
        })
        .detach();
}

// 提交前先校验草稿，再由主窗口取得全局保存标记；成功取得后锁住本弹窗，防止恢复或退出并发替库。
// 数据层按账号、房间、类型和抽奖编号定位记录，再核对序号及跟进版本，避免覆盖并发修改。
fn save(state: &Handle, host: ClaimsHost, window: &mut Window, cx: &mut App) {
    let mut panel = state.borrow_mut();
    if panel.busy {
        return;
    }
    let Some(editor) = &panel.editor else { return };
    let draft = Claim {
        stage: editor.stage,
        note: editor.note.read(cx).value().trim().to_owned(),
    };
    if let Err(err) = draft.validate() {
        panel.error = Some(err.to_string());
        window.refresh();
        return;
    }
    let original = editor.original.clone();
    let allowed = host.try_begin_save(cx);
    if !allowed {
        panel.error = Some("当前无法保存，请稍后再试。草稿已保留。".into());
        window.refresh();
        return;
    }
    panel.busy = true;
    panel.error = None;
    drop(panel);
    window.refresh();
    let target = Rc::downgrade(state);
    let task = cx
        .background_executor()
        .spawn(async move { db::save(&store::dir(), &original, &draft) });
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            // 退出等待由主窗口管理。即使弹窗已销毁，也必须释放保存标记。
            let state = target.upgrade();
            host.finish_save(state.is_some(), &result, cx);
            let Some(state) = state else { return };
            let _ = cx.update(|window, cx| {
                // 保存成功后的列表重读也须准入；恢复已开始时保留旧编辑器和快照，避免清稿后无法读取。
                let needs_read = result.is_ok() && !state.borrow().direct;
                let lease = if needs_read {
                    host.begin_read(cx)
                } else {
                    None
                };
                if needs_read && lease.is_none() {
                    let mut panel = state.borrow_mut();
                    panel.busy = false;
                    panel.saved = true;
                    panel.error = Some("跟进已保存；当前无法刷新，草稿与旧列表已保留。".into());
                    window.refresh();
                    return;
                }
                let refresh = state.borrow_mut().finish_save(result);
                if let Some((filter, page)) = refresh {
                    start_load(
                        &state,
                        filter,
                        page,
                        true,
                        lease.expect("列表刷新必须持有读取租约"),
                        window,
                        cx,
                    );
                } else {
                    window.refresh();
                }
            });
        })
        .detach();
}

fn filters(state: &Handle, panel: &Panel, host: ClaimsHost) -> Div {
    let choices = std::iter::once(None).chain(Stage::ALL.into_iter().map(Some));
    row()
        .gap_2()
        .flex_wrap()
        .children(choices.enumerate().map(|(i, stage)| {
            let state = state.clone();
            let host = host.clone();
            Button::new(("claim-filter", i))
                .small()
                .label(label(stage))
                .disabled(panel.show_loading())
                .when(stage == panel.filter, |b| b.primary())
                .on_click(move |_, window, cx| load(&state, &host, stage, 0, false, window, cx))
        }))
}

// 分页和刷新复用 load，单条读取失败可以回原列表；直接入口保存后“继续编辑”会重新读取最新版本。
fn list_footer(state: &Handle, panel: &Panel, p: Palette, host: ClaimsHost) -> Div {
    let filter = panel.filter;
    let page = panel.page;
    let navigate = |id: &'static str, title: &'static str, next: usize, disabled: bool| {
        let state = state.clone();
        let host = host.clone();
        Button::new(id)
            .small()
            .label(title)
            .disabled(panel.show_loading() || disabled)
            .on_click(move |_, w, cx| load(&state, &host, filter, next, false, w, cx))
    };
    let mut footer = row().gap_2().flex_wrap();
    if let Some(list) = panel.list.as_ref().filter(|_| panel.selected.is_none()) {
        let pages = list.total.div_ceil(PAGE_SIZE).max(1);
        footer = footer
            .child(
                text(format!("共 {} 条 · {}/{pages} 页", list.total, page + 1))
                    .text_sm()
                    .text_color(p.muted),
            )
            .child(navigate(
                "claims-prev",
                "上一页",
                page.saturating_sub(1),
                page == 0,
            ))
            .child(navigate(
                "claims-next",
                "下一页",
                page + 1,
                page + 1 >= pages,
            ));
    }
    if panel.selected.is_some() && !panel.direct && panel.error.is_some() {
        let state = state.clone();
        footer = footer.child(
            Button::new("claims-back")
                .small()
                .label("返回列表")
                .on_click(move |_, w, _| {
                    let mut panel = state.borrow_mut();
                    if !panel.busy && panel.editor.is_none() {
                        panel.selected = None;
                        panel.error = None;
                        w.refresh();
                    }
                }),
        );
    }
    if panel.selected.is_none() || panel.error.is_some() || panel.saved {
        let action = if panel.error.is_some() {
            "重试读取"
        } else if panel.direct {
            "继续编辑"
        } else {
            "刷新"
        };
        footer = footer.child(navigate("claims-refresh", action, page, false));
    }
    footer.child(
        Button::new("claims-close")
            .label("关闭")
            .small()
            .ml_auto()
            .on_click(|_, w, cx| w.close_dialog(cx)),
    )
}

// 复用记录展示口径生成奖品/开奖文案，列表才截断；本机序号帮助区分多账号同场中奖，避免展示 UID。
fn summary(entry: &Entry, p: Palette, compact: bool) -> Div {
    let record = &entry.record;
    let row = crate::lottery_display::record_row(record, crate::model::now());
    let info = format!(
        "{} · {} · {}",
        row.kind_label,
        crate::model::host_name(&record.info.host),
        row.draw_label()
    );
    let identity = format!(
        "本机记录 #{} · 房间 {} · 抽奖编号 {}",
        entry.seq, record.room, record.id
    );
    col()
        .gap_1()
        .min_w_0()
        .text_sm()
        .child(
            text(row.headline())
                .font_weight(FontWeight::SEMIBOLD)
                .when(compact, |t| t.line_clamp(2)),
        )
        .child(
            text(info)
                .text_xs()
                .text_color(p.muted)
                .when(compact, |t| t.truncate()),
        )
        .child(text(identity).text_xs().text_color(p.muted))
        .when_some(row.visible_detail(), |d, detail| {
            d.child(text(detail.to_owned()).when(compact, |t| t.line_clamp(2)))
        })
}

fn claim_row(
    state: &Handle,
    index: usize,
    entry: &Entry,
    p: Palette,
    host: ClaimsHost,
) -> Stateful<Div> {
    let stage = entry.claim.stage;
    let tone = match stage {
        Stage::Pending => p.amber,
        Stage::Waiting => p.blue,
        Stage::Done => p.green,
        Stage::Ignored => p.muted,
    };
    let state = state.clone();
    let seq = entry.seq;
    row()
        .id(("claim-row", index))
        .items_start()
        .py_3()
        .border_b_1()
        .border_color(p.line)
        .child(
            summary(entry, p, true)
                .flex_1()
                .when(!entry.claim.note.is_empty(), |d| {
                    d.child(
                        text(format!("备注 · {}", entry.claim.note))
                            .text_color(p.muted)
                            .line_clamp(2),
                    )
                }),
        )
        .child(
            col()
                .gap_2()
                .items_end()
                .child(badge(label(Some(stage)), tone, p))
                .child(
                    Button::new(("claim-edit", index))
                        .small()
                        .label("跟进")
                        .accessibility_label(format!("跟进本机中奖记录 #{}", entry.seq))
                        .on_click(move |_, w, cx| {
                            let lease = host.begin_read(cx);
                            let Some(lease) = lease else {
                                return;
                            };
                            let mut panel = state.borrow_mut();
                            if !panel.select_row(index, seq) {
                                return;
                            }
                            // 打开时重新读取该账号的最新备注，不用分页快照作为编辑基线。
                            let (filter, page) = (panel.filter, panel.page);
                            drop(panel);
                            start_load(&state, filter, page, false, lease, w, cx);
                        }),
                ),
        )
}

fn editor_body(state: &Handle, editor: &Editor, busy: bool, p: Palette) -> Div {
    let choices = Stage::ALL.into_iter().enumerate().map(|(i, stage)| {
        let state = state.clone();
        Button::new(("claim-stage", i))
            .small()
            .label(label(Some(stage)))
            .disabled(busy)
            .when(stage == editor.stage, |b| b.primary())
            .on_click(move |_, w, _| {
                let mut panel = state.borrow_mut();
                if panel.busy {
                    return;
                }
                if let Some(editor) = &mut panel.editor {
                    editor.stage = stage;
                }
                w.refresh();
            })
    });
    col()
        .gap_3()
        .text_sm()
        .pr_3()
        .child(
            summary(&editor.original, p, false)
                .bg(p.soft)
                .rounded_lg()
                .p_3(),
        )
        .child(
            row()
                .gap_2()
                .flex_wrap()
                .child(text("跟进状态"))
                .children(choices),
        )
        .child(text("备注（可选，最多 200 字）"))
        .child(
            Input::new(&editor.note)
                .aria_label("中奖跟进备注")
                .disabled(busy),
        )
        .child(
            text("仅保存在本机，随数据库一起备份。请勿填写敏感信息。")
                .text_xs()
                .text_color(p.muted),
        )
}

// 取消只丢本次草稿，保存中禁用；错误重试沿用同一原始基线，由数据层继续检查是否发生冲突。
fn editor_footer(state: &Handle, panel: &Panel, host: ClaimsHost) -> Div {
    let cancel = state.clone();
    let submit = state.clone();
    row()
        .gap_2()
        .justify_end()
        .child(
            Button::new("claim-cancel")
                .label("取消编辑")
                .disabled(panel.busy)
                .on_click(move |_, w, cx| {
                    if cancel.borrow_mut().cancel_edit() {
                        w.close_dialog(cx);
                    } else {
                        w.refresh();
                    }
                }),
        )
        .child(
            Button::new("claim-save")
                .primary()
                .label(if panel.busy {
                    "保存中…"
                } else if panel.error.is_some() {
                    "重试保存"
                } else {
                    "保存"
                })
                .disabled(panel.busy)
                .on_click(move |_, w, cx| save(&submit, host.clone(), w, cx)),
        )
}

#[cfg(test)]
pub(in crate::ui) fn check_restore_rejects_reads(
    owner: &WeakEntity<LotteryApp>,
    window: &mut Window,
    cx: &mut App,
) {
    let host = ClaimsHost::new(owner.clone());
    let record = Record {
        uid: 42,
        room: 8,
        kind: "anchor".into(),
        id: 1,
        title: "奖品".into(),
        status: "win".into(),
        detail: String::new(),
        end: 1,
        updated: 2,
        info: Default::default(),
    };
    let entry = Entry {
        seq: 20,
        record,
        claim: Claim {
            stage: Stage::Waiting,
            note: "保留原备注".into(),
        },
    };
    let state = Rc::new(RefCell::new(Panel {
        filter: Some(Stage::Pending),
        page: 1,
        error: Some("保留原错误".into()),
        list: Some(ClaimPage {
            rows: vec![entry.clone()],
            total: 13,
            page: 1,
        }),
        ..Default::default()
    }));
    let before = owner.update(cx, |ui, _| ui.data_reads.active()).unwrap();
    // 调用筛选、翻页和重试共用的真实 load；恢复拒绝后不得清页、改筛选或进入 busy。
    for (filter, page) in [(None, 0), (Some(Stage::Done), 2), (Some(Stage::Pending), 1)] {
        load(&state, &host, filter, page, false, window, cx);
        let panel = state.borrow();
        assert!(!panel.busy);
        assert_eq!((panel.filter, panel.page), (Some(Stage::Pending), 1));
        assert_eq!(panel.error.as_deref(), Some("保留原错误"));
        assert_eq!(panel.list.as_ref().unwrap().rows[0].claim, entry.claim);
    }
    state.borrow_mut().editor = Some(Editor::new(entry, window, cx));
    let input = state.borrow().editor.as_ref().unwrap().note.clone();
    input.update(cx, |input, cx| input.set_value("保留编辑草稿", window, cx));
    save(&state, host, window, cx);
    assert_eq!(input.read(cx).value().as_str(), "保留编辑草稿");
    assert!(state.borrow().editor.is_some() && !state.borrow().busy);
    assert_eq!(
        owner.update(cx, |ui, _| ui.data_reads.active()).unwrap(),
        before
    );
}

#[cfg(test)]
mod tests {
    use super::{Claim, ClaimPage, Entry, Panel, Record, Stage};

    #[test]
    fn page_turn_keeps_the_claim_list_but_changing_filter_does_not() {
        let mut panel = Panel {
            page: 1,
            saved: true,
            list: Some(ClaimPage {
                page: 1,
                total: 13,
                rows: Vec::new(),
            }),
            ..Default::default()
        };
        panel.begin_load(None, 0, false);
        assert!(panel.busy && !panel.show_loading() && panel.saved);
        assert_eq!(panel.page, 1);
        assert_eq!(panel.list.as_ref().unwrap().total, 13);
        panel.busy = false;
        panel.begin_load(Some(Stage::Waiting), 0, false);
        assert!(panel.show_loading() && !panel.saved && panel.list.is_none());
        assert_eq!((panel.filter, panel.page), (Some(Stage::Waiting), 0));
    }

    #[test]
    fn cancel_returns_to_original_page_or_closes_direct_entry_unless_saving() {
        let mut panel = Panel {
            page: 3,
            filter: Some(Stage::Waiting),
            error: Some("旧错误".into()),
            ..Default::default()
        };
        assert!(!panel.cancel_edit());
        assert_eq!((panel.page, panel.filter), (3, Some(Stage::Waiting)));
        assert!(panel.error.is_none());
        panel.direct = true;
        panel.busy = true;
        assert!(!panel.cancel_edit());
        panel.busy = false;
        assert!(panel.cancel_edit());
    }

    #[test]
    fn failed_save_keeps_selection_until_retry_and_refreshes_only_the_original_list() {
        let record = Record {
            uid: 42,
            room: 8,
            kind: "anchor".into(),
            id: 1,
            title: "奖品".into(),
            status: "win".into(),
            detail: String::new(),
            end: 1,
            updated: 2,
            info: Default::default(),
        };
        let mut panel = Panel {
            filter: Some(Stage::Pending),
            page: 1,
            list: Some(ClaimPage {
                rows: vec![Entry {
                    seq: 20,
                    record: record.clone(),
                    claim: Claim::default(),
                }],
                total: 13,
                page: 1,
            }),
            ..Default::default()
        };
        assert!(!panel.select_row(0, 19));
        assert!(panel.select_row(0, 20));
        assert!(!panel.select_row(0, 20));
        panel.busy = true;
        assert_eq!(panel.finish_save(Err(anyhow::anyhow!("写入失败"))), None);
        assert!(!panel.busy && !panel.saved);
        assert!(panel.error.as_deref().unwrap().contains("写入失败"));
        assert_eq!(panel.selected.as_ref(), Some(&record));
        panel.busy = true;
        assert_eq!(panel.finish_save(Ok(())), Some((Some(Stage::Pending), 1)));
        assert!(panel.saved && !panel.busy && panel.error.is_none() && panel.selected.is_none());

        let mut direct = Panel {
            direct: true,
            selected: Some(record.clone()),
            busy: true,
            ..Default::default()
        };
        assert_eq!(direct.finish_save(Ok(())), None);
        assert!(direct.saved && !direct.busy);
        assert_eq!(direct.selected, Some(record));
    }
}
