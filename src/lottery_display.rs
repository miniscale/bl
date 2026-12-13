//! 将账本记录转换为界面分组、计数和文案的纯展示逻辑。
//!
//! 调用方传入时间；展示层不写账本，也不会因经过开奖时间就推断中奖或未中奖。
//! 只为当前页面构建拥有数据的行，同时返回下一次确实需要刷新显示的时间边界。
use crate::ledger::Record;
use crate::lottery_info::battery_value;
use std::{collections::HashSet, fmt::Write, rc::Rc};

/// 计数覆盖全部去重记录，每个文本列表最多包含 limit 行；仅供测试兼容旧文本接口。
#[cfg(test)]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Panels {
    pub active: Vec<String>,
    pub ended: Vec<String>,
    pub history: Vec<String>,
    pub active_count: usize,
    pub ended_count: usize,
    pub history_count: usize,
}

/// 展示行同时保留完整账本记录和中文标签，不为显示效果改写原始状态与说明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordRow {
    pub record: Record,
    pub kind_label: String,
    pub status_label: &'static str,
    pub timing: String,
}

impl RecordRow {
    /// 账号只参与内部去重，不出现在记录或剪贴板文本中。
    pub fn display_line(&self) -> String {
        let row = &self.record;
        let mut line = format!(
            "类型 {} · 主播 {} · 奖品 {} · 抽奖ID {} · 状态 {} [{}] · {} · 说明: {}",
            self.kind_label,
            host_name(&row.info.host),
            row.display_title(),
            row.id,
            self.status_label,
            row.status,
            self.timing,
            row.detail
        );
        for (label, value) in self.extra_fields() {
            if label != "主播" && !value.is_empty() {
                let _ = write!(line, "\n{label}：{value}");
            }
        }
        line
    }

    /// 列表和卡片只展示有值的来源和条件，编号仍在详情和复制文本里。
    pub fn summary(&self) -> String {
        let info = &self.record.info;
        let mut line = format!("主播 {}", host_name(info.host.trim()));
        if self.record.kind == "red" && !info.sender.trim().is_empty() {
            let _ = write!(line, " · 发包人 {}", info.sender.trim());
        }
        if !info.requirement.trim().is_empty() {
            let _ = write!(line, " · 条件 {}", info.requirement.trim());
        }
        line
    }

    /// 总价始终标明属于奖池。本人所得只从已确认的中奖说明展示。
    pub fn prize_summary(&self) -> Option<String> {
        let info = &self.record.info;
        if self.record.kind != "red" {
            return None;
        }
        let mut pool = info.total_price.map(|price| format!("奖池总值 {}", battery_value(price)));
        if !info.awards.trim().is_empty() {
            let line = pool.get_or_insert_with(|| "奖池".into());
            line.push_str(if info.total_price.is_some() { " · " } else { " " });
            line.push_str(info.awards.trim());
        }
        pool
    }

    pub fn headline(&self) -> String {
        let title = self.record.display_title().trim();
        let title = if title.is_empty() { &self.kind_label } else { title };
        let count = self.record.info.awards.trim();
        if self.record.kind == "anchor" && !count.is_empty() {
            format!("{title} · {count}")
        } else {
            title.to_owned()
        }
    }

    /// 常规确认已由状态标签表示。保留中奖、失败、资格限制和未知结果的原文。
    pub fn visible_detail(&self) -> Option<&str> {
        let detail = self.record.detail.trim();
        if detail.is_empty() || monitor_only(&self.record)
            || matches!(self.record.status.as_str(), "joined" | "lose")
            || (self.record.status == "ended" && detail == "已结束或结束时间未知")
        {
            return None;
        }
        Some(detail)
    }

    pub fn short_status(&self) -> &'static str {
        match self.record.status.as_str() {
            "found" => "未参与",
            "skipped" if monitor_only(&self.record) => "仅监控",
            "skipped" => "已跳过",
            _ => self.status_label,
        }
    }

    pub fn draw_label(&self) -> String {
        if matches!(self.record.status.as_str(), "win" | "lose" | "ended") {
            if let Some(time) = local_time(self.record.end) {
                return format!("开奖 {time}");
            }
        }
        self.timing.clone()
    }

    fn extra_fields(&self) -> Vec<(&'static str, String)> {
        let info = &self.record.info;
        let mut fields = Vec::with_capacity(7);
        if self.record.kind == "red" {
            fields.push(("红包奖池", info.awards.clone()));
            fields.push((
                "奖池总价值",
                info.total_price.map(battery_value).unwrap_or_default(),
            ));
            fields.push(("发红包人", info.sender.clone()));
        } else if !info.awards.is_empty() {
            fields.push(("奖品数量", info.awards.clone()));
        }
        fields.push(("主播", info.host.clone()));
        fields.push(("开奖时间", local_time(self.record.end).unwrap_or_default()));
        fields.push(("参与条件", info.requirement.clone()));
        fields
    }

    /// 浮层和详情窗口共用快照，使用绝对开奖时间，避免悬停期间倒计时停住。
    pub fn detail_fields(&self) -> Vec<(&'static str, String)> {
        let mut fields = self.extra_fields();
        fields.insert(0, ("抽奖编号", self.record.id.to_string()));
        let reason = if self.record.status == "skipped" && !monitor_only(&self.record) {
            "跳过原因"
        } else {
            "状态说明"
        };
        fields.push((reason, self.record.detail.clone()));
        for (_, value) in &mut fields {
            if value.is_empty() {
                *value = "未记录".into();
            }
        }
        fields
    }
}

fn host_name(host: &str) -> &str {
    if host.trim().is_empty() { "未知主播" } else { host }
}

fn terminal(row: &Record) -> bool {
    matches!(row.status.as_str(), "win" | "lose" | "result_unknown" | "ended")
}

pub(crate) fn ended(row: &Record, now: u64) -> bool {
    terminal(row) || (row.end > 0 && row.end <= now) || (row.awaiting_result() && row.end == 0)
}

fn local_time(unix_seconds: u64) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
    };
    if unix_seconds == 0 {
        return None;
    }
    // FILETIME 使用从 1601 年起的 100ns 计数。异常时间戳不应导致渲染溢出。
    let ticks = unix_seconds
        .checked_add(11_644_473_600)?
        .checked_mul(10_000_000)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // 两次调用同步写入独立的栈变量，空时区指针表示使用系统当前时区。
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
        {
            return None;
        }
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond
    ))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PendingFilter {
    #[default]
    All,
    Unjoined,
    Skipped,
}

// 旧版和当前引擎都将「仅监控」保存为 skipped。展示时与资格、费用等跳过原因分开。
fn monitor_only(row: &Record) -> bool {
    row.status == "skipped" && row.detail == crate::ledger::MONITOR_ONLY
}

/// 计数覆盖全部去重记录，每个展示列表最多包含 limit 行。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordPanels {
    pub pending: Vec<Rc<RecordRow>>,
    pub active: Vec<Rc<RecordRow>>,
    pub ended: Vec<Rc<RecordRow>>,
    pub history: Vec<Rc<RecordRow>>,
    pub pending_count: usize,
    pub skipped_count: usize,
    pub active_count: usize,
    pub ended_count: usize,
    pub history_count: usize,
}

impl RecordPanels {
    pub fn pending_total(&self, filter: PendingFilter) -> usize {
        match filter {
            PendingFilter::All => self.pending_count,
            PendingFilter::Unjoined => self.pending_count - self.skipped_count,
            PendingFilter::Skipped => self.skipped_count,
        }
    }
}

/// 决定需要构建哪个页面的行；Counts 只统计，避免后台或非记录页复制完整记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordPage {
    Counts,
    Pending(PendingFilter),
    Active,
    Ended,
    History,
    #[cfg(test)]
    All,
}

/// 文本测试与原生列表共用分组和排序规则，避免两种展示路径产生不同结果。
#[cfg(test)]
pub fn panels(rows: &[Record], now: u64, limit: usize) -> Panels {
    let result = record_panels(rows, now, limit);
    let lines = |rows: Vec<Rc<RecordRow>>| rows.into_iter().map(|row| row.display_line()).collect();
    Panels {
        active: lines(result.active),
        ended: lines(result.ended),
        history: lines(result.history),
        active_count: result.active_count,
        ended_count: result.ended_count,
        history_count: result.history_count,
    }
}

/// 使用传入时间构建全部分组，不修改账本或自行读取时钟。
/// 相同账号/房间/类别/ID 保留最新更新，时间相同时保留输入顺序中的首项。
/// 经过开奖时刻只改变展示分组与时间文案，不改变原始参与状态。
#[cfg(test)]
pub fn record_panels(rows: &[Record], now: u64, limit: usize) -> RecordPanels {
    page_panels(rows, now, limit, RecordPage::All).0
}

/// 同时返回下一次会影响当前页文案或全局计数的时间边界。
/// 没有时间驱动变化时返回 None，调用方可在账本版本变化前复用现有展示数据。
#[cfg(test)]
pub fn page_panels(
    rows: &[Record],
    now: u64,
    limit: usize,
    page: RecordPage,
) -> (RecordPanels, Option<u64>) {
    RecordSnapshot::new(0, rows.to_vec()).panels(now, limit, page)
}

/// 每个账本版本只做一次稳定排序和去重，倒计时仅更新分组和文案。
pub struct RecordSnapshot {
    pub revision: u64,
    rows: Vec<Record>,
}

impl RecordSnapshot {
    pub fn new(revision: u64, mut rows: Vec<Record>) -> Self {
        rows.sort_by_key(|row| std::cmp::Reverse(row.updated));
        let mut seen = HashSet::with_capacity(rows.len());
        rows.retain(|row| seen.insert((row.uid, row.room, row.kind.clone(), row.id)));
        Self { revision, rows }
    }

    pub fn panels(&self, now: u64, limit: usize, page: RecordPage) -> (RecordPanels, Option<u64>) {
        ordered_panels(&self.rows, now, limit, page)
    }
}

/// SQLite 已按更新时间和序号排序，并通过唯一索引保证身份不重复。
pub fn ordered_panels(rows: &[Record], now: u64, limit: usize, page: RecordPage) -> (RecordPanels, Option<u64>) {
    let mut result = RecordPanels::default();
    let mut next_refresh = None;
    let show = |group| match page {
        #[cfg(test)]
        RecordPage::All => true,
        RecordPage::Pending(PendingFilter::All) => matches!(group, RecordPage::Pending(_)),
        _ => page == group,
    };
    for row in rows {
        let terminal = terminal(row);
        result.history_count += 1;
        // 先按开奖时刻归档。参与待确认可能已提交，不能算作尚未参与。
        let group = if ended(row, now) {
            result.ended_count += 1;
            Some((RecordPage::Ended, &mut result.ended))
        } else if row.awaiting_result() {
            result.active_count += 1;
            Some((RecordPage::Active, &mut result.active))
        } else if matches!(row.status.as_str(), "found" | "skipped" | "rejected") {
            result.pending_count += 1;
            let filter = if matches!(row.status.as_str(), "skipped" | "rejected") && !monitor_only(row) {
                result.skipped_count += 1;
                PendingFilter::Skipped
            } else {
                PendingFilter::Unjoined
            };
            Some((RecordPage::Pending(filter), &mut result.pending))
        } else {
            None
        };
        // 即使当前页不显示记录，未来的开奖时刻也会改变全局分组计数。
        if row.end > now && !terminal {
            next_refresh = Some(next_refresh.map_or(row.end, |old: u64| old.min(row.end)));
        }
        // 先过滤再应用显示上限，避免较早的跳过记录被其他状态挤出页面。
        let group = group.filter(|(target, rows)| show(*target) && rows.len() < limit);
        let history_row = show(RecordPage::History) && result.history.len() < limit;
        if history_row || group.is_some() {
            // 可见倒计时或已过秒数每秒更新；超期和终态文案保持稳定，无需逐秒重建。
            if row.end != 0 && !terminal && !row.result_expired(now) {
                let boundary = now.saturating_add(1);
                next_refresh = Some(next_refresh.map_or(boundary, |old| old.min(boundary)));
            }
            let display = Rc::new(record_row(row, now));
            if history_row {
                result.history.push(display.clone());
            }
            if let Some((_, rows)) = group {
                rows.push(display);
            }
        }
    }
    (result, next_refresh)
}

/// 中文标签解释原始状态，时间文案独立计算；未知状态不宣称已经参与。
pub(crate) fn record_row(row: &Record, now: u64) -> RecordRow {
    let kind = match row.kind.as_str() {
        "anchor" => "天选",
        "red" => "红包",
        other => other,
    };
    let status = match row.status.as_str() {
        "joined" => "已参与",
        "uncertain" => "参与待确认",
        "rejected" => "参与被拒绝",
        "win" => "已中奖",
        "lose" => "未中奖",
        "result_unknown" => "结果未知",
        "ended" => "已结束",
        "found" => "已发现（未参与）",
        "skipped" if monitor_only(row) => "未参与（仅监控）",
        "skipped" => "已跳过（未参与）",
        _ => "未知状态（未确认参与）",
    };
    let terminal = terminal(row);
    let pending = row.awaiting_result();
    let timing = if row.end == 0 {
        "开奖时间未知".to_string()
    } else if row.result_expired(now) || row.status == "result_unknown" {
        "已停止补查 · 结果未知".to_string()
    } else if pending && row.end <= now {
        format!("开奖后等待补查（已过 {}）", crate::duration_format::format_seconds(now - row.end))
    } else if terminal {
        "已结束".to_string()
    } else if row.end <= now {
        format!("已过开奖时间 {}", crate::duration_format::format_seconds(now - row.end))
    } else {
        format!("剩余 {}", crate::duration_format::format_seconds(row.end - now))
    };
    RecordRow {
        record: row.clone(),
        kind_label: kind.to_string(),
        status_label: status,
        timing,
    }
}

/// 只解析文本开头的房间字段，避免从奖品或说明中误取形似房间号的文本。
#[cfg(test)]
pub fn room_from_line(line: &str) -> Option<u64> {
    let rest = line.strip_prefix("房间 ")?;
    let (room, _) = rest.split_once(" · ")?;
    if room.is_empty() || !room.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let room = room.parse().ok()?;
    if room == 0 {
        return None;
    }
    Some(room)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(status: &str, end: u64, updated: u64, id: u64) -> Record {
        Record {
            uid: 7,
            room: 42,
            kind: "anchor".into(),
            id,
            title: "测试奖品".into(),
            status: status.into(),
            detail: "未经改写的原始detail".into(),
            end,
            updated,
            info: Default::default(),
        }
    }

    #[test]
    fn one_snapshot_covers_sixty_ticks_across_deadline() {
        let mut rows: Vec<_> = (1..5000).map(|i| record("win", 1, i, i)).collect();
        rows.push(record("joined", 130, 5000, 5000));
        rows.push(record("lose", 130, 5000, 5000));
        let snapshot = RecordSnapshot::new(7, rows);
        for now in 100..160 {
            let (panels, _) = snapshot.panels(now, 20, RecordPage::Active);
            assert_eq!(panels.history_count, 5000);
            assert_eq!(panels.active_count, usize::from(now < 130));
            assert_eq!(panels.ended_count, 5000 - panels.active_count);
        }
    }

    #[test]
    fn pending_filters_apply_before_limits_and_preserve_counts() {
        let rows = [
            record("found", 180, 20, 1),
            Record {
                detail: crate::ledger::MONITOR_ONLY.into(),
                ..record("skipped", 200, 30, 2)
            },
            record("skipped", 150, 10, 3),
            record("skipped", 180, 5, 4),
            record("uncertain", 180, 40, 4),
            record("joined", 200, 35, 5),
            record("ended", 500, 12, 6),
        ];
        for (filter, expected) in [
            (PendingFilter::All, vec![2, 1, 3]),
            (PendingFilter::Unjoined, vec![2, 1]),
            (PendingFilter::Skipped, vec![3]),
        ] {
            for limit in [0, 1, 10] {
                let (panels, deadline) =
                    page_panels(&rows, 100, limit, RecordPage::Pending(filter));
                assert_eq!(
                    (
                        panels.pending_count,
                        panels.skipped_count,
                        panels.history_count
                    ),
                    (3, 1, 6)
                );
                assert_eq!((panels.active_count, panels.ended_count), (2, 1));
                assert_eq!(panels.pending_total(filter), expected.len());
                assert_eq!(
                    panels
                        .pending
                        .iter()
                        .map(|r| r.record.id)
                        .collect::<Vec<_>>(),
                    expected[..limit.min(expected.len())]
                );
                assert!(
                    panels.history.is_empty()
                        && panels.active.is_empty()
                        && panels.ended.is_empty()
                );
                assert_eq!(deadline, Some(if limit == 0 { 150 } else { 101 }));
            }
        }
        let (counts, deadline) = page_panels(&rows, 100, 10, RecordPage::Counts);
        assert_eq!(
            (counts.pending_count, counts.pending.len(), deadline),
            (3, 0, Some(150))
        );
        let result = record_panels(&rows, 150, 10);
        assert_eq!(
            (
                result.pending_count,
                result.skipped_count,
                result.ended_count
            ),
            (2, 0, 2)
        );
        assert_eq!(result.pending[0].status_label, "未参与（仅监控）");
        assert_eq!(result.ended[1].status_label, "已跳过（未参与）");
        assert_eq!(record_panels(&rows, 200, 10).ended_count, 6);
    }

    #[test]
    fn legacy_and_enriched_records_hide_account_in_all_display_text() {
        let mut row: Record = serde_json::from_value(serde_json::json!({
            "uid": 998877665544u64, "room": 42, "kind":"red", "id": 12,
            "title":"人气红包", "status":"skipped", "detail":"未满足粉丝团资格，已跳过",
            "end": 0, "updated": 1
        }))
        .unwrap();
        assert!(row.info.is_empty());
        let legacy = record_row(&row, 100);
        assert!(legacy
            .detail_fields()
            .contains(&("红包奖池", "未记录".into())));
        assert!(legacy
            .detail_fields()
            .contains(&("开奖时间", "未记录".into())));
        assert_eq!(local_time(u64::MAX), None);
        row.info = crate::lottery_info::LotteryInfo::capture(
            "red",
            "白云",
            &serde_json::json!({
                "awards": [{"gift_name":"棒棒糖", "num":5}, {"gift_name":"人气票", "num":5}],
                "total_price":2000, "sender_uinfo": {"base":{"name":"池塘"},"uid":12345678},
                "join_requirement":2
            }),
        );
        let restored: Record = serde_json::from_slice(&serde_json::to_vec(&row).unwrap()).unwrap();
        assert_eq!(restored, row);
        let new = record_row(&restored, 100);
        let fields = new.detail_fields();
        assert!(!fields.iter().any(|(label, _)| *label == "直播间"));
        for (key, value) in [
            ("主播", "白云"),
            ("发红包人", "池塘"),
            ("红包奖池", "棒棒糖×5、人气票×5"),
            ("奖池总价值", "20 电池"),
            ("参与条件", "需要粉丝团资格"),
            ("跳过原因", row.detail.as_str()),
        ] {
            assert!(fields.contains(&(key, value.to_owned())));
            assert!(new.display_line().contains(value));
        }
        for entry in [legacy, new] {
            let visible = format!(
                "{} {} {:?}",
                entry.summary(),
                entry.display_line(),
                entry.detail_fields()
            );
            assert!(!visible.to_ascii_lowercase().contains("uid"));
            assert!(!visible.contains("998877665544") && !visible.contains("12345678"));
        }
        assert_eq!(battery_value(0), "0 电池");
        assert_eq!(battery_value(105), "1.05 电池");
        assert_eq!(battery_value(120), "1.2 电池");
    }

    #[test]
    fn compact_red_record_separates_pool_from_personal_result() {
        let mut row = record("win", 100, 110, 998877);
        row.kind = "red".into();
        row.title = "人气红包".into();
        row.detail = "本人获得 棒棒糖×1，请核对官方到账记录".into();
        row.info = crate::lottery_info::LotteryInfo::capture("red", "星河", &serde_json::json!({
            "sender_name": "白云", "require_text": "关注主播", "total_price": 105,
            "awards": [{"gift_name":"棒棒糖", "num":5}]
        }));
        let entry = record_row(&row, 120);
        assert_eq!(entry.summary(), "主播 星河 · 发包人 白云 · 条件 关注主播");
        assert_eq!(entry.prize_summary().as_deref(), Some("奖池总值 1.05 电池 · 棒棒糖×5"));
        assert_eq!(entry.visible_detail(), Some(row.detail.as_str()));
        assert_eq!(entry.draw_label(), format!("开奖 {}", local_time(100).unwrap()));
        assert!(entry.detail_fields().contains(&("抽奖编号", "998877".into())));
        row.info.total_price = None;
        assert_eq!(record_row(&row, 120).prize_summary().as_deref(), Some("奖池 棒棒糖×5"));
        row.info.awards.clear();
        row.info.total_price = Some(0);
        assert_eq!(record_row(&row, 120).prize_summary().as_deref(), Some("奖池总值 0 电池"));
    }

    #[test]
    fn compact_records_keep_reasons_and_hide_empty_or_redundant_lines() {
        let mut row = record("joined", 120, 99, 9);
        row.info.awards = "3 份".into();
        let active = record_row(&row, 100);
        assert_eq!(active.headline(), "测试奖品 · 3 份");
        assert_eq!(active.prize_summary(), None);
        assert_eq!(active.visible_detail(), None);
        assert!(active.display_line().contains(&row.detail));
        assert_eq!(active.draw_label(), "剩余 20 秒");
        row.kind = "red".into();
        row.title.clear();
        row.info = Default::default();
        row.status = "skipped".into();
        row.detail = crate::ledger::MONITOR_ONLY.into();
        let legacy = record_row(&row, 100);
        assert_eq!(legacy.short_status(), "仅监控");
        assert_eq!(legacy.headline(), "红包");
        assert_eq!(legacy.prize_summary(), None);
        assert_eq!(legacy.visible_detail(), None);
        row.detail = "粉丝团资格未满足".into();
        for status in ["skipped", "ended", "uncertain", "rejected", "result_unknown"] {
            row.status = status.into();
            assert_eq!(record_row(&row, 150).visible_detail(), Some(row.detail.as_str()));
        }
    }

    #[test]
    fn pending_moves_to_ended_at_exact_draw_time() {
        for status in ["joined", "uncertain"] {
            let rows = [record(status, 100, 1, 1)];
            let before = panels(&rows, 99, 10);
            assert_eq!((before.active_count, before.ended_count), (1, 0));
            assert!(before.active[0].contains("剩余 1 秒"));
            for now in [100, 101] {
                let after = panels(&rows, now, 10);
                assert_eq!((after.active_count, after.ended_count), (0, 1));
                assert!(after.ended[0].contains("开奖后等待补查"));
                assert!(!after.ended[0].contains("剩余"));
                assert_eq!(after.history_count, 1);
            }
        }
    }

    #[test]
    fn expired_pending_records_stop_the_elapsed_counter_even_before_monitor_start() {
        for status in ["joined", "uncertain", "result_unknown"] {
            let row = record(status, 100, 1, 1);
            let result = record_panels(&[row.clone()], 86500, 10);
            assert_eq!(result.ended[0].timing, "已停止补查 · 结果未知");
            assert_eq!(result.ended[0].record, row);
            assert!(!result.ended[0].display_line().contains("开奖后等待补查"));
        }
        assert_eq!(
            record_panels(&[record("win", 100, 1, 1)], 86500, 10).ended[0].timing,
            "已结束"
        );
    }

    #[test]
    fn missing_time_is_archived_without_countdown_or_false_draw_claim() {
        for status in ["joined", "uncertain"] {
            for now in [0, 100, u64::MAX] {
                let result = panels(&[record(status, 0, 1, 1)], now, 10);
                assert_eq!((result.active_count, result.ended_count), (0, 1));
                assert!(result.ended[0].contains("开奖时间未知"));
                assert!(!result.ended[0].contains("剩余"));
                assert!(!result.ended[0].contains("开奖后等待补查"));
            }
        }
    }

    #[test]
    fn final_states_are_ended_even_with_future_or_missing_draw_time() {
        for status in ["win", "lose", "result_unknown", "ended"] {
            for end in [0, 99, 100, 101] {
                let result = panels(&[record(status, end, 1, 1)], 100, 10);
                assert_eq!((result.active_count, result.ended_count), (0, 1));
                assert!(!result.ended[0].contains("剩余"));
                assert!(!result.ended[0].contains("开奖后等待补查"));
                if status == "lose" { assert!(result.ended[0].contains("未中奖 [lose]")); }
            }
        }
    }

    #[test]
    fn discovery_skip_and_unknown_do_not_claim_participation() {
        for status in ["found", "skipped", "new_status"] {
            for end in [0, 101] {
                let result = panels(&[record(status, end, 1, 1)], 100, 10);
                assert_eq!(
                    (
                        result.active_count,
                        result.ended_count,
                        result.history_count
                    ),
                    (0, 0, 1)
                );
                assert!(!result.history[0].contains("已参与"));
                assert!(!result.history[0].contains("开奖后等待补查"));
                assert!(result.history[0].contains(status));
            }
            let expired = panels(&[record(status, 100, 1, 1)], 100, 10);
            assert_eq!(
                (
                    expired.active_count,
                    expired.ended_count,
                    expired.history_count
                ),
                (0, 1, 1)
            );
        }
    }

    #[test]
    fn newest_first_with_stable_ties_and_latest_duplicate_wins() {
        let rows = [
            record("joined", 200, 10, 1),
            record("uncertain", 200, 20, 2),
            record("found", 200, 20, 3),
            record("win", 200, 30, 1),
            record("ended", 200, 20, 2),
        ];
        let result = panels(&rows, 100, 10);
        assert_eq!(result.history_count, 3);
        assert!(result.history[0].contains("抽奖ID 1 · 状态 已中奖"));
        assert!(result.history[1].contains("抽奖ID 2 · 状态 参与待确认"));
        assert!(result.history[2].contains("抽奖ID 3 · 状态 已发现"));
        assert_eq!((result.active_count, result.ended_count), (1, 1));
    }

    #[test]
    fn limit_is_per_panel_and_does_not_change_counts_or_deduplication() {
        let rows = [
            record("win", 100, 40, 1),
            record("joined", 200, 30, 2),
            record("win", 100, 20, 3),
            record("joined", 200, 10, 4),
            record("joined", 200, 1, 1),
        ];
        for limit in [0, 1, 2, usize::MAX] {
            let result = panels(&rows, 100, limit);
            assert_eq!(
                (
                    result.active_count,
                    result.ended_count,
                    result.history_count
                ),
                (2, 2, 4)
            );
            assert_eq!(result.active.len(), limit.min(2));
            assert_eq!(result.ended.len(), limit.min(2));
            assert_eq!(result.history.len(), limit.min(4));
            if limit > 0 {
                assert!(result.active[0].contains("抽奖ID 2"));
            }
        }
        assert_eq!(panels(&[], 100, 10), Panels::default());
    }

    #[test]
    fn one_open_page_preserves_order_counts_and_raw_records_at_draw_and_expiry() {
        let rows = [
            record("win", 100, 40, 1),
            record("joined", 200, 30, 2),
            record("uncertain", 100, 20, 3),
            record("joined", 200, 1, 1),
        ];
        let before = rows.clone();
        for time in [0, 99, 100, 199, 200, 86499, 86500] {
            for limit in [0, 1, 10] {
                let all = record_panels(&rows, time, limit);
                for page in [
                    RecordPage::Counts,
                    RecordPage::Active,
                    RecordPage::Ended,
                    RecordPage::History,
                ] {
                    let (selected, _) = page_panels(&rows, time, limit, page);
                    assert_eq!(
                        (
                            selected.active_count,
                            selected.ended_count,
                            selected.history_count
                        ),
                        (all.active_count, all.ended_count, all.history_count)
                    );
                    assert_eq!(
                        selected.active,
                        if page == RecordPage::Active {
                            all.active.clone()
                        } else {
                            vec![]
                        }
                    );
                    assert_eq!(
                        selected.ended,
                        if page == RecordPage::Ended {
                            all.ended.clone()
                        } else {
                            vec![]
                        }
                    );
                    assert_eq!(
                        selected.history,
                        if page == RecordPage::History {
                            all.history.clone()
                        } else {
                            vec![]
                        }
                    );
                }
            }
        }
        assert_eq!(rows, before);
    }

    #[test]
    fn refresh_deadlines_skip_static_rows_but_cover_counts_and_visible_timing() {
        let pending = [record("joined", 200, 1, 1)];
        assert_eq!(
            page_panels(&pending, 100, 10, RecordPage::Counts).1,
            Some(200)
        );
        assert_eq!(
            page_panels(&pending, 100, 10, RecordPage::Active).1,
            Some(101)
        );
        assert_eq!(
            page_panels(&pending, 100, 0, RecordPage::Active).1,
            Some(200)
        );
        let (ended, deadline) = page_panels(&pending, 200, 10, RecordPage::Ended);
        assert!(ended.ended[0].timing.contains("已过 0 秒"));
        assert_eq!(deadline, Some(201));
        let cutoff = pending[0].result_deadline();
        let (waiting, deadline) = page_panels(&pending, cutoff - 1, 10, RecordPage::Ended);
        assert!(waiting.ended[0].timing.contains("等待补查"));
        assert_eq!(deadline, Some(cutoff));
        let (expired, deadline) = page_panels(&pending, cutoff, 10, RecordPage::Ended);
        assert!(expired.ended[0].timing.contains("已停止补查"));
        assert_eq!(deadline, None);
        for status in ["win", "lose", "ended", "result_unknown"] {
            assert_eq!(
                page_panels(&[record(status, 200, 1, 1)], 100, 10, RecordPage::History).1,
                None
            );
        }
        assert_eq!(
            page_panels(&[record("uncertain", 0, 1, 1)], 0, 10, RecordPage::Ended).1,
            None
        );
        let duplicate = [record("win", 200, 2, 1), record("joined", 200, 1, 1)];
        assert_eq!(page_panels(&duplicate, 100, 10, RecordPage::Counts).1, None);
    }

    #[test]
    fn deduplication_key_includes_account_room_kind_and_lottery() {
        let base = record("joined", 200, 1, 1);
        let mut account = base.clone();
        account.uid += 1;
        let mut room = base.clone();
        room.room += 1;
        let mut kind = base.clone();
        kind.kind = "red".into();
        let mut lottery = base.clone();
        lottery.id += 1;
        let result = panels(&[base.clone(), base, account, room, kind, lottery], 100, 10);
        assert_eq!(result.history_count, 5);
        assert_eq!(result.active_count, 5);
        assert!(result.active.iter().any(|line| line.contains("类型 红包")));
    }

    #[test]
    fn complete_copy_and_prefix_parsing_resist_prize_spoofing() {
        let mut row = record("joined", 200, 1, 12);
        row.title = "房间 999 · 假奖品".into();
        row.detail = "原始\n房间 888 · 保留细节".into();
        let result = panels(&[row], 100, 10);
        let line = &result.active[0];
        for text in [
            "主播 未知主播 · ",
            "类型 天选",
            "奖品 房间 999 · 假奖品",
            "抽奖ID 12",
            "状态 已参与 [joined]",
            "说明: 原始\n房间 888 · 保留细节",
        ] {
            assert!(line.contains(text));
        }
        assert!(!line.to_lowercase().contains("uid"));
        assert_eq!(room_from_line(line), None);
        assert_eq!(
            room_from_line("房间 18446744073709551615 · 奖品"),
            Some(u64::MAX)
        );
        for invalid in [
            "房间 0 · ",
            "房间 000 · ",
            "奖品 房间 42 · ",
            " 房间 42 · ",
            "房间 +42 · ",
            "房间 -42 · ",
            "房间 ４２ · ",
            "房间 42x · ",
            "房间 42· ",
            "房间 42 ·",
            "房间  · ",
            "房间 18446744073709551616 · ",
            "房间 1 奖品 房间 42 · ",
        ] {
            assert_eq!(room_from_line(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn red_titles_follow_pool_or_type_without_changing_filter_title() {
        let mut row: Record = serde_json::from_value(serde_json::json!({
            "uid":1,"room":2,"kind":"red","id":3,"title":"人气红包","status":"joined",
            "end":0,"updated":0,"detail":"","info":{"awards":"电池红包×20"}
        })).unwrap();
        assert_eq!(row.display_title(), "电池红包");
        assert!(record_row(&row, 0).display_line().contains("奖品 电池红包"));
        for (data, expected) in [
            (serde_json::json!({"rp_type":3}), "电池红包"),
            (serde_json::json!({"rp_type":3,"awards":[{"gift_name":"人气票"}]}), "电池红包"),
            (serde_json::json!({"rp_type":3,"awards":[{"gift_name":"亲密度"}]}), "电池红包"),
            (serde_json::json!({"rp_type":4,"awards":[{"gift_name":"电池"}]}), "亲密度红包"),
            (serde_json::json!({"rp_type":4}), "亲密度红包"),
            (serde_json::json!({"awards":[{"gift_name":"人气票"}],"total_price":100000}), "人气红包"),
            (serde_json::json!({"awards":[{"gift_name":"电池"},{"gift_name":"人气票"}]}), "人气红包"),
        ] {
            row.info = crate::lottery_info::LotteryInfo::capture("red", "", &data);
            assert_eq!(row.display_title(), expected);
            assert_eq!(row.title, "人气红包");
        }
    }

    #[test]
    fn structured_row_keeps_raw_fields_and_the_complete_text_contract() {
        let mut row = record("uncertain", 100, 23, 12);
        row.kind = "red".into();
        row.title = "房间 999 · 红包  原始奖品".into();
        row.detail = "接口未确认\n房间 888 · 原始  detail".into();
        let original = row.clone();
        let rows = [row];
        let result = record_panels(&rows, 100, 10);
        assert_eq!(result.active_count, 0);
        assert_eq!((result.ended_count, result.history_count), (1, 1));
        let display = &result.ended[0];
        assert_eq!(display.record, original);
        assert_eq!(rows[0], original);
        assert_eq!(display.kind_label, "红包");
        assert_eq!(display.status_label, "参与待确认");
        assert_eq!(display.timing, "开奖后等待补查（已过 0 秒）");
        let expected = "类型 红包 · 主播 未知主播 · 奖品 房间 999 · 红包  原始奖品 · 抽奖ID 12 · 状态 参与待确认 [uncertain] · 开奖后等待补查（已过 0 秒） · 说明: 接口未确认\n房间 888 · 原始  detail";
        let expected = format!("{expected}\n开奖时间：{}", local_time(100).unwrap());
        assert_eq!(display.display_line(), expected);
        assert_eq!(panels(&rows, 100, 10).ended, vec![expected]);
        assert_eq!(room_from_line(&display.display_line()), None);
    }

    #[test]
    fn structured_panels_keep_full_counts_stable_ties_and_account_boundaries() {
        let winning = record("win", 200, 40, 1);
        let mut other_account = winning.clone();
        other_account.uid += 1;
        other_account.status = "joined".into();
        let rows = [
            record("joined", 200, 1, 1),
            winning.clone(),
            other_account.clone(),
            record("uncertain", 200, 30, 2),
            record("joined", 0, 20, 3),
        ];
        for limit in [0, 1, 10] {
            let result = record_panels(&rows, 100, limit);
            assert_eq!(
                (
                    result.active_count,
                    result.ended_count,
                    result.history_count
                ),
                (2, 2, 4)
            );
            assert_eq!(result.active.len(), limit.min(2));
            assert_eq!(result.ended.len(), limit.min(2));
            assert_eq!(result.history.len(), limit.min(4));
            if limit > 0 {
                assert_eq!(result.history[0].record, winning);
                assert_eq!(result.ended[0].record.status, "win");
                assert_eq!(result.ended[0].timing, "已结束");
                assert_eq!(result.active[0].record, other_account);
            }
            if limit > 1 {
                assert_eq!(result.history[1].record, other_account);
                assert_eq!(result.ended[1].record.status, "joined");
                assert_eq!(result.ended[1].timing, "开奖时间未知");
            }
        }
        assert_eq!(record_panels(&[], 100, 10), RecordPanels::default());
    }
}
