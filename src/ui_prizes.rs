//! 本机中奖台账：只读分页，天选复用跟进编辑器，红包只允许显式切换核对标记。
use super::feature_host::ClaimsHost;
use super::view::{row, text};
use super::*;
use crate::{
    database::{
        self,
        claims::{self, Claim, Entry, Stage, PAGE_SIZE},
    },
    lottery_info::{battery_value, PersonalAmount, PrizeQuality},
    record::Record,
    ui_layout::Palette,
};
use rusqlite::{params, Connection, TransactionBehavior};

#[derive(Clone, Default, PartialEq)]
struct Filter {
    kind: Option<&'static str>,
    category: Option<&'static str>,
    progress: Option<&'static str>,
    keyword: String,
    page: usize,
}

impl Filter {
    fn turns_page(&self, other: &Self) -> bool {
        self.page != other.page
            && self.kind == other.kind
            && self.category == other.category
            && self.progress == other.progress
            && self.keyword == other.keyword
    }
}

struct Prize {
    // 账号别名为该账号在本库最早的中奖序号，不展示 UID，也不用别名查库或写入。
    alias: i64,
    entry: Entry,
    category: String,
    progress: String,
}

struct PrizePage {
    rows: Vec<Prize>,
    total: usize,
    page: usize,
}

#[derive(Default)]
pub(super) struct Prizes {
    scroll: ScrollHandle,
    search: Option<(Entity<InputState>, Subscription)>,
    filter: Filter,
    list: Option<PrizePage>,
    error: Option<String>,
    loading: bool,
    refresh_after_dialog: bool,
    // 换页或替库重置后，之前绘制的行按钮和异步回调都不能继续操作新快照。
    generation: Rc<()>,
}

const COLUMNS: &str = "r.seq,r.uid,r.room,r.kind,r.lot,r.payload";
const WINS: &str = "r.status='win' AND r.kind IN ('red','anchor')";
const JOIN_CLAIMS: &str = "LEFT JOIN lottery_claims c USING(uid,room,kind,lot)";

// 天选的显式标注也能在原跟进编辑器中查看和移除，占用同一备注的字数预算。
const VIRTUAL: &str = "【台账·虚拟】";
const PHYSICAL: &str = "【台账·实物】";
const RECEIVED: &str = "【台账·实物已收货】";

#[derive(Clone, Copy)]
enum Mark {
    Red,
    Virtual,
    Physical,
    Waiting,
    Received,
    Clear,
}

fn split_note(note: &str) -> (&'static str, &str) {
    for prefix in [VIRTUAL, PHYSICAL, RECEIVED] {
        if let Some(body) = note.strip_prefix(prefix) {
            return (prefix, body);
        }
    }
    ("", note)
}

fn anchor_draft(entry: &Entry, mark: Mark) -> Result<Claim> {
    ensure!(claims::eligible(&entry.record), "只有天选中奖可编辑跟进");
    let (tag, body) = split_note(&entry.claim.note);
    let old = entry.claim.stage;
    let (prefix, stage) = match mark {
        Mark::Virtual if old != Stage::Waiting => (VIRTUAL, old),
        Mark::Physical => (PHYSICAL, old),
        Mark::Waiting => (PHYSICAL, Stage::Waiting),
        Mark::Received => (RECEIVED, Stage::Done),
        Mark::Clear if !tag.is_empty() => ("", old),
        _ => anyhow::bail!("该记录不能使用这个标记"),
    };
    let draft = Claim {
        stage,
        note: format!("{prefix}{body}"),
    };
    draft
        .validate()
        .context("标注与原备注合计须在 200 字内，请先编辑跟进")?;
    Ok(draft)
}

fn read_entry(row: &rusqlite::Row<'_>) -> Result<Entry> {
    let record: Record = serde_json::from_str(row.get_ref(5)?.as_str()?)?;
    ensure!(
        record.status == "win"
            && matches!(record.kind.as_str(), "red" | "anchor")
            && record.uid.to_string() == row.get_ref(1)?.as_str()?
            && record.room.to_string() == row.get_ref(2)?.as_str()?
            && record.kind == row.get_ref(3)?.as_str()?
            && record.id.to_string() == row.get_ref(4)?.as_str()?,
        "中奖记录与索引不一致"
    );
    let code: i64 = row.get(6)?;
    let stage = Stage::ALL
        .into_iter()
        .find(|stage| *stage as i64 == code)
        .context("无法识别中奖跟进状态")?;
    let claim = Claim {
        stage,
        note: row.get(7)?,
    };
    claim.validate()?;
    Ok(Entry {
        seq: row.get(0)?,
        record,
        claim,
    })
}

fn read_page(db: &Connection, filter: &Filter) -> Result<PrizePage> {
    let tx = db.unchecked_transaction()?;
    let has_claims: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lottery_claims')",
        [],
        |r| r.get(0),
    )?;
    let (join, stage, note) = if has_claims {
        (JOIN_CLAIMS, "coalesce(c.stage,0)", "coalesce(c.note,'')")
    } else {
        ("", "0", "''")
    };
    // 使用历史检索投影，房号与活动号精确匹配，关键词按字面量匹配，包含跟进备注。
    let (search, matches) = if filter.keyword.is_empty() {
        ("", "?3=''".to_owned())
    } else {
        ("JOIN lottery_search p ON p.seq=r.seq", format!(
            "(r.room=?3 OR r.lot=?3 OR instr(p.title,?3)>0 OR instr(p.host,?3)>0
               OR instr(p.awards,?3)>0 OR instr(p.detail,?3)>0 OR instr(p.derived,?3)>0 OR instr({note},?3)>0)"
        ))
    };
    // 不按标题猜奖品类别。红包只信明确的个人电池/亲密度单位，且绝不进入天选跟进或收货队列。
    let category = format!(
        "CASE WHEN r.kind='red' THEN CASE WHEN
        json_extract(r.payload,'$.info.pending_prize_count') IS NULL AND
        (json_type(r.payload,'$.info.personal_amount.battery')='integer'
          OR json_type(r.payload,'$.info.personal_amount.intimacy')='integer')
        THEN '虚拟' ELSE '待分类' END
        WHEN instr({note},'{VIRTUAL}')=1 THEN '虚拟'
        WHEN instr({note},'{PHYSICAL}')=1 OR instr({note},'{RECEIVED}')=1 THEN '实物'
        ELSE '待分类' END"
    );
    let progress = format!(
        "CASE WHEN r.kind='red' THEN CASE
        WHEN {note}<>'' OR {stage} NOT IN (0,2) THEN '旧跟进'
        WHEN {stage}=2 THEN '已核对' ELSE '待核对' END
        WHEN {stage}=1 THEN '待收货'
        WHEN {stage}=2 AND instr({note},'{RECEIVED}')=1 THEN '已收货'
        WHEN {stage}=2 THEN '已处理' WHEN {stage}=3 THEN '已忽略' ELSE '待处理' END"
    );
    let from = format!(
        "FROM lottery_records r {join} {search} WHERE {WINS}
        AND (?1 IS NULL OR r.kind=?1) AND (?2 IS NULL OR ({progress})=?2) AND {matches}
        AND (?4 IS NULL OR ({category})=?4)"
    );
    let total: usize = tx.query_row(
        &format!("SELECT count(*) {from}"),
        params![
            filter.kind,
            filter.progress,
            filter.keyword,
            filter.category
        ],
        |r| r.get(0),
    )?;
    let page = filter.page.min(total.saturating_sub(1) / PAGE_SIZE);
    let mut rows = Vec::with_capacity(PAGE_SIZE);
    if total > 0 {
        // 别名独立于搜索和页号。只取当前页的正文，计数、账号归属和进度来自同一快照。
        let mut stmt = tx.prepare(&format!(
            "WITH items AS MATERIALIZED (
                SELECT {COLUMNS},{stage},{note},r.updated,{category} AS category,{progress} AS progress {from}
                ORDER BY r.updated DESC,r.seq LIMIT ?5 OFFSET ?6
             ), accounts AS (
                SELECT r.uid,min(r.seq) AS label FROM lottery_records r WHERE {WINS} GROUP BY r.uid
             ) SELECT items.*,accounts.label FROM items JOIN accounts USING(uid)
               ORDER BY items.updated DESC,items.seq"
        ))?;
        let mut cursor = stmt.query(params![
            filter.kind,
            filter.progress,
            filter.keyword,
            filter.category,
            PAGE_SIZE,
            page * PAGE_SIZE
        ])?;
        while let Some(r) = cursor.next()? {
            rows.push(Prize {
                alias: r.get(11)?,
                entry: read_entry(r)?,
                category: r.get(9)?,
                progress: r.get(10)?,
            });
        }
    }
    tx.commit()?;
    Ok(PrizePage { rows, total, page })
}

// 旧版红包也可能留有跟进备注或其他阶段，不能把它们当成简单核对标记覆盖。
fn red_action(entry: &Entry) -> Option<(Stage, &'static str)> {
    if entry.record.kind != "red" || entry.record.status != "win" || !entry.claim.note.is_empty() {
        return None;
    }
    match entry.claim.stage {
        Stage::Pending => Some((Stage::Done, "标记已核对")),
        Stage::Done => Some((Stage::Pending, "撤销核对")),
        _ => None,
    }
}

fn mark_red(db: &mut Connection, original: &Entry) -> Result<()> {
    let (stage, _) = red_action(original).context("该记录不能切换红包核对标记")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    claims::ensure_schema(&tx)?;
    let current = {
        let mut stmt = tx.prepare(&format!(
            "SELECT {COLUMNS},coalesce(c.stage,0),coalesce(c.note,'') FROM lottery_records r
             {JOIN_CLAIMS} WHERE r.seq=? AND r.status='win' AND r.kind='red'"
        ))?;
        let mut rows = stmt.query([original.seq])?;
        read_entry(rows.next()?.context("红包已变化，请刷新后重试")?)?
    };
    ensure!(
        current.record == original.record && current.claim == original.claim,
        "红包或核对标记已变化，请刷新后重试"
    );
    let r = &current.record;
    let changed = tx.execute(
        "INSERT INTO lottery_claims(uid,room,kind,lot,stage,note) VALUES(?,?,'red',?,?,'')
         ON CONFLICT(uid,room,kind,lot) DO UPDATE SET stage=excluded.stage",
        params![
            r.uid.to_string(),
            r.room.to_string(),
            r.id.to_string(),
            stage as i64
        ],
    )?;
    ensure!(changed == 1, "核对标记未保存");
    database::sync::record_claim_edit(
        &tx,
        r,
        &Claim {
            stage,
            note: String::new(),
        },
    )?;
    tx.commit()?;
    Ok(())
}

fn prize_name(r: &Record) -> String {
    if r.kind == "anchor" {
        return crate::lottery_display::record_row(r, crate::model::now()).headline();
    }
    // 红包标题、奖池和总价值都不是本人所得。礼物名称只在中奖说明中保留。
    let detail = r.detail.trim();
    let name = match r.info.personal_amount {
        Some(PersonalAmount::Battery(n)) => battery_value(n),
        Some(PersonalAmount::Intimacy(n)) => format!("{n} 亲密度"),
        Some(PersonalAmount::Gift(n)) if detail.is_empty() => format!("礼物 ×{n}"),
        _ if detail.is_empty() => "个人奖品未记录".into(),
        _ => detail
            .strip_prefix("本人获得 ")
            .and_then(|s| s.strip_suffix("，请核对官方到账记录"))
            .unwrap_or(detail)
            .to_owned(),
    };
    if r.info.prize_quality == PrizeQuality::InferredBattery || r.info.pending_prize_count.is_some()
    {
        format!("{name}（单位待核实）")
    } else if r.info.personal_amount.is_none() && r.info.prize_quality == PrizeQuality::Amount {
        format!("{name}（旧记录文案）")
    } else {
        name
    }
}

impl LotteryApp {
    fn prizes_available(&self) -> bool {
        self.page == Page::Tools
            && self.tools_tab == 7
            && !self.ui_suspended
            && !self.preview
            && !self.exiting
            && !self.claim_saving
    }

    fn prizes_active(&self) -> bool {
        self.prizes_available() && !self.prizes.loading
    }

    fn load_prizes(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let Some(lease) = self.begin_data_read(cx, !self.prizes_active()) else {
            return;
        };
        let state = &mut self.prizes;
        let turning = state.list.is_some() && state.filter.turns_page(&filter);
        if !turning {
            if state.filter != filter {
                state.scroll.set_offset(Default::default());
            }
            state.filter = filter.clone();
            state.list = None;
        }
        let requested = filter.page;
        state.loading = true;
        state.error = None;
        state.refresh_after_dialog = false;
        // 在途操作由 loading 拦截；换页完成后再让旧页绘制的所有回调失效。
        let generation = state.generation.clone();
        let task = cx.background_executor().spawn(async move {
            let result = database::read_only(&store::dir()).and_then(|db| read_page(&db, &filter));
            (result, lease)
        });
        cx.spawn(async move |weak, cx| {
            let (result, _lease) = task.await;
            let _ = weak.update(cx, |ui, cx| {
                let state = &mut ui.prizes;
                if !Rc::ptr_eq(&state.generation, &generation) {
                    return;
                }
                state.loading = false;
                state.generation = Rc::new(());
                if turning {
                    state.scroll.set_offset(Default::default());
                }
                match result {
                    Ok(list) => {
                        state.filter.page = list.page;
                        state.list = Some(list);
                    }
                    Err(e) => {
                        state.list = None;
                        state.filter.page = requested;
                        state.error = Some(format!("台账读取失败，请刷新重试：{e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        if !turning {
            cx.notify();
        }
    }

    fn search_prizes(&mut self, mut filter: Filter, cx: &mut Context<Self>) {
        let Some((input, _)) = &self.prizes.search else {
            return;
        };
        filter.keyword = input.read(cx).value().trim().to_owned();
        filter.page = 0;
        self.load_prizes(filter, cx);
    }

    pub(super) fn prizes_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let outer = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .text_sm()
            .text_color(p.ink);
        if self.preview {
            return outer.child(text("预览模式不读取或写入本机中奖台账。"));
        }
        if self.prizes.search.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder("奖品、主播、备注、房间号或抽奖编号")
            });
            let events = cx.subscribe_in(&input, window, |ui, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    ui.search_prizes(ui.prizes.filter.clone(), cx);
                }
            });
            self.prizes.search = Some((input, events));
        }
        let blocked = self.data_directory_gate(cx).restore_pending_or_busy();
        if !blocked
            && self.prizes_active()
            && ((self.prizes.list.is_none() && self.prizes.error.is_none())
                || (self.prizes.refresh_after_dialog && !window.has_active_dialog(cx)))
        {
            self.load_prizes(self.prizes.filter.clone(), cx);
        }
        let state = &self.prizes;
        // 有旧页时避免搜索、筛选和行按钮集体变灰；实际读写仍须通过 prizes_active。
        let loading = state.loading && state.list.is_none();
        let disabled = blocked || !self.prizes_available() || loading;
        let mut content = div().flex().flex_col().gap_3().pr_3()
            .child(text("中奖奖品 · 本机所有账号").font_weight(FontWeight::SEMIBOLD).flex_shrink_0())
            .child(text("账号代号为该账号在本库首条中奖记录的序号。标记仅供核对，不发起领奖；到账以官方记录为准。")
                .text_xs().text_color(p.muted).flex_shrink_0())
            .child(text("天选快捷标注写在跟进备注开头，保留原文。标为待收货或已收货会同时标为实物并更新跟进进度。")
                .text_xs().text_color(p.muted).flex_shrink_0());
        let mut kinds = row().flex_wrap().gap_2().flex_shrink_0();
        for (i, (kind, label)) in [
            (None, "全部类型"),
            (Some("red"), "红包"),
            (Some("anchor"), "天选"),
        ]
        .into_iter()
        .enumerate()
        {
            kinds = kinds.child(
                Button::new(("prizes-kind", i))
                    .small()
                    .label(label)
                    .disabled(disabled)
                    .toggled(state.filter.kind == kind)
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        ui.search_prizes(
                            Filter {
                                kind,
                                progress: None,
                                ..ui.prizes.filter.clone()
                            },
                            cx,
                        );
                    })),
            );
        }
        let mut categories = row().flex_wrap().gap_2().flex_shrink_0();
        for (i, label) in ["全部分类", "虚拟", "实物", "待分类"]
            .into_iter()
            .enumerate()
        {
            let category = (i != 0).then_some(label);
            categories = categories.child(
                Button::new(("prizes-category", i))
                    .small()
                    .label(label)
                    .disabled(disabled)
                    .toggled(state.filter.category == category)
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        ui.search_prizes(
                            Filter {
                                category,
                                ..ui.prizes.filter.clone()
                            },
                            cx,
                        );
                    })),
            );
        }
        let mut stages = row().flex_wrap().gap_2().flex_shrink_0();
        for (i, label) in [
            "全部进度",
            "待核对",
            "已核对",
            "待处理",
            "待收货",
            "已收货",
            "已处理",
            "已忽略",
        ]
        .into_iter()
        .enumerate()
        {
            let progress = (i != 0).then_some(label);
            if progress.is_some()
                && state
                    .filter
                    .kind
                    .is_some_and(|k| (k == "red") != matches!(label, "待核对" | "已核对"))
            {
                continue;
            }
            stages = stages.child(
                Button::new(("prizes-stage", i))
                    .small()
                    .label(label)
                    .disabled(disabled)
                    .toggled(state.filter.progress == progress)
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        ui.search_prizes(
                            Filter {
                                progress,
                                ..ui.prizes.filter.clone()
                            },
                            cx,
                        );
                    })),
            );
        }
        content =
            content.child(kinds).child(categories).child(stages).child(
                row()
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&state.search.as_ref().unwrap().0)
                                .aria_label("搜索中奖台账")
                                .cleanable(true)
                                .disabled(disabled),
                        ),
                    )
                    .child(
                        Button::new("prizes-search")
                            .label("搜索")
                            .primary()
                            .disabled(disabled)
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.search_prizes(ui.prizes.filter.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new("prizes-refresh")
                            .label("刷新")
                            .disabled(disabled)
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.load_prizes(ui.prizes.filter.clone(), cx)
                            })),
                    ),
            );
        if blocked {
            content = content.child(text("恢复数据库期间暂停查看台账。"));
        } else if loading {
            content = content.child(text("正在读取中奖台账…"));
        } else {
            if let Some(error) = &state.error {
                content = content.child(text(error.clone()).text_color(p.danger).flex_shrink_0());
            }
            if let Some(list) = &state.list {
                let pages = list.total.div_ceil(PAGE_SIZE).max(1);
                let page = list.page;
                let mut pager = row().flex_wrap().flex_shrink_0().child(text(format!(
                    "共 {} 条 · 第 {} / {pages} 页",
                    list.total,
                    page + 1
                )));
                for (id, label, next, end) in [
                    ("prizes-prev", "上一页", page.saturating_sub(1), page == 0),
                    ("prizes-next", "下一页", page + 1, page + 1 >= pages),
                ] {
                    pager = pager.child(
                        Button::new(id)
                            .small()
                            .label(label)
                            .disabled(disabled || end)
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                ui.load_prizes(
                                    Filter {
                                        page: next,
                                        ..ui.prizes.filter.clone()
                                    },
                                    cx,
                                )
                            })),
                    );
                }
                if !state.filter.keyword.is_empty() {
                    pager = pager.child(
                        text(format!("当前关键词：{}", state.filter.keyword)).text_color(p.muted),
                    );
                }
                content = content.child(pager);
                if list.rows.is_empty() {
                    content =
                        content.child(text("暂无匹配的中奖记录，可切换分类或清空关键词后搜索。"));
                }
                for prize in &list.rows {
                    content =
                        content.child(prize_row(prize, state.generation.clone(), disabled, p, cx));
                }
            }
        }
        outer.child(crate::ui_scroll::scroll_area(
            "prizes-scroll",
            &state.scroll,
            content,
        ))
    }
}

fn prize_row(
    prize: &Prize,
    generation: Rc<()>,
    disabled: bool,
    p: Palette,
    cx: &mut Context<LotteryApp>,
) -> Stateful<Div> {
    let Prize {
        alias,
        entry,
        category,
        progress,
    } = prize;
    let seq = entry.seq;
    let r = &entry.record;
    let red = r.kind == "red";
    let stage = entry.claim.stage;
    let tone = match stage {
        Stage::Pending => p.amber,
        Stage::Waiting => p.blue,
        Stage::Done => p.green,
        Stage::Ignored => p.muted,
    };
    let mut head = row()
        .flex_wrap()
        .gap_2()
        .child(text(if red { "红包" } else { "天选" }).text_color(p.accent))
        .child(text(format!("账号 #{alias} · 记录 #{seq}")))
        .child(text(category.clone()).text_color(p.muted))
        .child(text(progress.clone()).text_color(tone));
    let mut actions = row().flex_wrap().gap_2();
    let button = |id: &'static str, label: &'static str, mark: Option<Mark>| {
        let owner = cx.weak_entity();
        let generation = generation.clone();
        Button::new((id, seq as usize))
            .small()
            .label(label)
            .disabled(disabled)
            .accessibility_label(format!("{label} · 本机记录 #{seq}"))
            .on_click(move |_, window, cx| {
                let Some(entity) = owner.upgrade() else {
                    return;
                };
                let ui = entity.read(cx);
                if !ui.prizes_active()
                    || ui.data_directory_gate(cx).restore_pending_or_busy()
                    || !Rc::ptr_eq(&generation, &ui.prizes.generation)
                {
                    return;
                }
                let Some(prize) = ui
                    .prizes
                    .list
                    .as_ref()
                    .and_then(|page| page.rows.iter().find(|item| item.entry.seq == seq))
                else {
                    return;
                };
                let entry = prize.entry.clone();
                if let Some(mark) = mark {
                    mark_from_page(owner.clone(), entry, mark, generation.clone(), cx);
                } else {
                    entity.update(cx, |ui, cx| {
                        ui.show_claim_for(&entry.record, window, cx);
                        ui.prizes.refresh_after_dialog = true;
                    });
                }
            })
    };
    if red {
        if let Some((_, label)) = red_action(entry) {
            head = head.child(button("prizes-red", label, Some(Mark::Red)));
        } else {
            head = head.child(text("旧跟进只读").text_xs().text_color(p.muted));
        }
    } else {
        head = head.child(button("prizes-edit", "编辑跟进", None));
        let (tag, _) = split_note(&entry.claim.note);
        if tag != VIRTUAL && stage != Stage::Waiting {
            actions = actions.child(button("prizes-virtual", "标为虚拟", Some(Mark::Virtual)));
        }
        if tag != PHYSICAL && tag != RECEIVED {
            actions = actions.child(button("prizes-physical", "标为实物", Some(Mark::Physical)));
        }
        if tag != PHYSICAL || stage != Stage::Waiting {
            actions = actions.child(button("prizes-waiting", "标为待收货", Some(Mark::Waiting)));
        }
        if tag != RECEIVED || stage != Stage::Done {
            actions = actions.child(button(
                "prizes-received",
                "标为已收货",
                Some(Mark::Received),
            ));
        }
        if !tag.is_empty() {
            actions = actions.child(button("prizes-clear", "移除分类标注", Some(Mark::Clear)));
        }
    }
    let mut body = div()
        .id(("prizes-row", seq as usize))
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_1()
        .p_3()
        .bg(p.soft)
        .rounded_lg()
        .child(head)
        .child(text(prize_name(r)).font_weight(FontWeight::SEMIBOLD))
        .child(
            text(format!(
                "{} · 房间 {} · 抽奖编号 {} · 更新 {}",
                crate::model::host_name(&r.info.host),
                r.room,
                r.id,
                crate::model::local_timestamp(Some(r.updated))
            ))
            .text_xs()
            .text_color(p.muted),
        );
    if !red {
        body = body.child(actions);
    }
    if !red && !r.detail.is_empty() {
        body = body.child(text(r.detail.clone()));
    }
    if !entry.claim.note.is_empty() {
        body = body.child(text(format!("备注 · {}", entry.claim.note)));
    }
    body
}

fn mark_from_page(
    owner: WeakEntity<LotteryApp>,
    original: Entry,
    mark: Mark,
    generation: Rc<()>,
    cx: &mut App,
) {
    let host = ClaimsHost::new(owner.clone());
    if !host.try_begin_save(cx) {
        return;
    }
    let task = cx.background_executor().spawn(async move {
        match mark {
            Mark::Red => database::open_existing(&store::dir())
                .and_then(|mut db| mark_red(&mut db, &original)),
            _ => anchor_draft(&original, mark)
                .and_then(|draft| claims::save(&store::dir(), &original, &draft)),
        }
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        host.finish_save(true, &result, cx);
        let _ = owner.update(cx, |ui, cx| {
            if !Rc::ptr_eq(&generation, &ui.prizes.generation) {
                return;
            }
            if let Err(error) = result {
                ui.prizes.error = Some(format!("标记保存失败：{error}"));
                ui.prizes.scroll.set_offset(Default::default());
            } else {
                ui.prizes.list = None;
                ui.prizes.error = None;
            }
            cx.notify();
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{
        anchor_draft, claims, database, mark_red, prize_name, read_page, red_action, Claim, Filter,
        Mark, PersonalAmount, PrizeQuality, Record, Result, Stage, PAGE_SIZE,
    };
    use crate::webdav::tests::Sandbox;

    fn win(id: u64, kind: &str) -> Record {
        Record {
            uid: u64::MAX,
            room: 789,
            kind: kind.into(),
            id,
            title: "实物礼包".into(),
            status: "win".into(),
            detail: String::new(),
            end: 1,
            updated: 2,
            info: Default::default(),
        }
    }

    #[test]
    fn only_same_listing_paging_keeps_the_previous_snapshot() {
        let current = Filter {
            kind: Some("anchor"),
            category: Some("实物"),
            progress: Some("待处理"),
            keyword: "奖品".into(),
            page: 1,
        };
        let mut next = current.clone();
        assert!(!current.turns_page(&next));
        next.page = 2;
        assert!(current.turns_page(&next) && next.turns_page(&current));
        next.keyword = "主播".into();
        assert!(!current.turns_page(&next));
        next.keyword = current.keyword.clone();
        next.progress = None;
        assert!(!current.turns_page(&next));
    }

    #[test]
    fn page_limits_after_filtering_and_preserves_account_aliases() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = database::open(&dir.0)?;
        let mut rows: Vec<_> = (0..=PAGE_SIZE as u64).map(|i| win(i, "anchor")).collect();
        rows.push(Record {
            uid: 2,
            title: "限定%奖".into(),
            ..win(0, "anchor")
        });
        rows.push(Record {
            status: "lose".into(),
            ..win(50, "red")
        });
        rows.push(win(0, "other"));
        database::save(&mut db, &rows)?;
        let db = database::read_only(&dir.0)?;
        let last = read_page(
            &db,
            &Filter {
                page: usize::MAX,
                ..Default::default()
            },
        )?;
        assert_eq!(
            (last.total, last.page, last.rows.len()),
            (PAGE_SIZE + 2, 1, 2)
        );
        assert_ne!(last.rows[0].alias, last.rows[1].alias);
        let hit = read_page(
            &db,
            &Filter {
                keyword: "%".into(),
                category: Some("待分类"),
                progress: Some("待处理"),
                ..Default::default()
            },
        )?;
        assert_eq!(hit.total, 1);
        assert_eq!(hit.rows[0].alias, last.rows[1].alias);
        Ok(())
    }

    #[test]
    fn red_marks_are_isolated_reversible_and_reject_stale_or_legacy_edits() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = database::open(&dir.0)?;
        let mut red = win(42, "red");
        red.info.total_price = Some(99999);
        assert_eq!(prize_name(&red), "个人奖品未记录");
        red.info.personal_amount = Some(PersonalAmount::Battery(105));
        red.info.prize_quality = PrizeQuality::Amount;
        assert_eq!(prize_name(&red), "1.05 电池");
        database::save(
            &mut db,
            &[
                red.clone(),
                Record {
                    uid: 2,
                    ..red.clone()
                },
                win(42, "anchor"),
            ],
        )?;
        let filter = Filter {
            category: Some("虚拟"),
            kind: Some("red"),
            ..Default::default()
        };
        let first = read_page(&db, &filter)?.rows.remove(0).entry;
        mark_red(&mut db, &first)?;
        assert!(mark_red(&mut db, &first).is_err());
        let checked = read_page(
            &db,
            &Filter {
                progress: Some("已核对"),
                ..filter.clone()
            },
        )?;
        assert_eq!(checked.total, 1);
        assert_eq!(checked.rows[0].entry.record, red);
        mark_red(&mut db, &checked.rows[0].entry)?;
        db.execute_batch("UPDATE lottery_claims SET stage=1,note='旧备注' WHERE kind='red'")?;
        assert!(mark_red(&mut db, &first).is_err());
        assert!(red_action(&read_page(&db, &filter)?.rows[0].entry).is_none());
        assert_eq!(
            read_page(
                &db,
                &Filter {
                    progress: Some("待收货"),
                    ..Default::default()
                }
            )?
            .total,
            0
        );
        assert_eq!(claims::reminder_counts(&dir.0)?, (1, 0));
        Ok(())
    }

    #[test]
    fn explicit_receipt_preserves_note_and_is_not_plain_done() -> Result<()> {
        let dir = Sandbox::new();
        let mut db = database::open(&dir.0)?;
        let r = win(45, "anchor");
        database::save(&mut db, std::slice::from_ref(&r))?;
        let note = Claim {
            stage: Stage::Done,
            note: "保留📦".into(),
        };
        claims::save(&dir.0, &claims::single(&dir.0, &r)?, &note)?;
        let filter = Filter {
            progress: Some("已收货"),
            category: Some("实物"),
            keyword: "保留".into(),
            ..Default::default()
        };
        assert_eq!(read_page(&db, &filter)?.total, 0);
        let old = claims::single(&dir.0, &r)?;
        claims::save(&dir.0, &old, &anchor_draft(&old, Mark::Received)?)?;
        let mut item = read_page(&db, &filter)?.rows.remove(0).entry;
        assert_eq!(anchor_draft(&item, Mark::Clear)?, note);
        assert_eq!(anchor_draft(&item, Mark::Waiting)?.stage, Stage::Waiting);
        item.claim.note = "字".repeat(200);
        assert!(anchor_draft(&item, Mark::Virtual).is_err());
        Ok(())
    }
}
