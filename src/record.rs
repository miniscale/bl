//! 持久化与运行期共用的记录领域类型和状态规则；不依赖账本或存储实现。
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::{Mutex, OnceLock}};

/// 主动补查窗口从开奖时刻起算，重启或重新启用补查均不延长。
pub const RESULT_RECOVERY_SECONDS: u64 = 24 * 60 * 60;
// 无开奖时间且未核实的发现提示只在待参与页保留一天，原始记录和状态仍可查询。
pub const HINT_RETENTION_SECONDS: u64 = 24 * 60 * 60;
pub const HINT_STATUSES: [&str; 2] = ["found", "skipped"];
pub const RECENT_RECORDS: usize = 1000;
pub const TERMINAL_STATUSES: &[&str] = &["win", "lose", "ended", "result_unknown"];
pub const AWAITING_STATUSES: &[&str] = &["joined", "uncertain"];
// 已有提交或结果证据的状态：防重判断与操作日志共用同一份集合。
pub const SUBMITTED_STATUSES: &[&str] =
    &["uncertain", "rejected", "joined", "win", "lose", "result_unknown"];
// 这里只筛选允许清理的状态。数据库还要求开奖时间已知，且开奖和更新都早于保留期边界。
pub const PRUNABLE_STATUSES: &[&str] =
    &["found", "skipped", "ended", "lose", "rejected", "result_unknown"];
pub const MONITOR_ONLY: &str = "仅监控，自动参与未开启";

/// 调度、通知和工作集共用的活动键。字段顺序也决定同一时刻排队时的先后次序。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RecordId {
    pub(crate) uid: u64,
    pub(crate) room: u64,
    pub(crate) red: bool,
    pub(crate) id: u64,
}
impl RecordId {
    pub fn new(row: &Record) -> Self {
        Self::from_parts(row.uid, row.room, &row.kind, row.id)
    }
    pub(crate) fn from_parts(uid: u64, room: u64, kind: &str, id: u64) -> Self {
        Self { uid, room, red: kind == "red", id }
    }
    pub(crate) fn kind(self) -> &'static str {
        if self.red { "red" } else { "anchor" }
    }
    pub fn find(self, rows: &[Record]) -> Option<&Record> {
        rows.iter().find(|row| row.uid == self.uid && row.room == self.room
            && row.kind == self.kind() && row.id == self.id)
    }
}

// 自动参与唤醒时间仅存在于进程内。视图快照仍携带 RecordId，展示层可从此表读取，
// 同时账本序列化、同步和备份格式完全不受调度状态影响。
fn planned_times() -> &'static Mutex<HashMap<RecordId, u64>> {
    static TIMES: OnceLock<Mutex<HashMap<RecordId, u64>>> = OnceLock::new();
    TIMES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn set_planned_time(key: RecordId, due: Option<u64>) {
    let mut times = planned_times().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(due) = due {
        times.insert(key, due);
    } else {
        times.remove(&key);
    }
}

/// 账号、房间、抽奖类别和抽奖编号共同确定一条记录。
/// 发送参与请求前先写入 `uncertain` 防止重提，收到参与确认后才转为 `joined`。中奖还需独立证据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub uid: u64,
    pub room: u64,
    pub kind: String,
    pub id: u64,
    pub title: String,
    pub status: String,
    pub detail: String,
    pub end: u64,
    pub updated: u64,
    #[serde(default, skip_serializing_if = "crate::lottery_info::LotteryInfo::is_empty")]
    pub info: crate::lottery_info::LotteryInfo,
}
impl Record {
    /// 自动参与的运行期计划时间，不属于持久化记录。
    pub fn planned_time(&self) -> Option<u64> {
        // 只有红包和天选会创建自动参与计划。遗留或未知类型即使与某个已计划活动
        // 共用账号、房间和编号，也不能读取另一条记录的计划时间。
        if !matches!(self.kind.as_str(), "red" | "anchor") {
            return None;
        }
        planned_times().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&RecordId::new(self)).copied()
    }
    // 只为通用红包标题推导更具体的名称。保留原始标题，参与筛选还会另取当次响应的完整奖品名。
    pub fn display_title(&self) -> &str {
        if self.kind == "red" {
            if let Some(title) = self.info.derived_red_title(&self.title) { return title; }
        }
        &self.title
    }
    /// 账号必须进入标识，避免切换账号后错误复用其他账号的参与证据。
    pub fn key(&self) -> String { format!("{}:{}:{}:{}", self.uid, self.room, self.kind, self.id) }
    pub fn awaiting_result(&self) -> bool { AWAITING_STATUSES.contains(&self.status.as_str()) }
    pub fn terminal(&self) -> bool { TERMINAL_STATUSES.contains(&self.status.as_str()) }
    /// 无时刻的发现和未提交的跳过记录按最后更新时间归档，保留原状态和原因。
    pub fn hint_archive_at(&self) -> Option<u64> {
        (self.end == 0 && HINT_STATUSES.contains(&self.status.as_str()))
            .then(|| self.updated.saturating_add(HINT_RETENTION_SECONDS))
    }
    /// 供界面分组和工作集裁剪使用，与数据库的结束条件保持一致。已归档的记录仍可能在等结果。
    pub fn ended(&self, time: u64) -> bool {
        self.terminal() || (self.end > 0 && self.end <= time) || (self.end == 0 && self.awaiting_result())
            || self.hint_archive_at().is_some_and(|deadline| time >= deadline)
    }
    // 除最近千条外，仍保留未归档项、未来开奖项和全部待确认项，后者包括尚未写入过期状态的记录。
    pub(crate) fn keep_in_working_set(&self, time: u64) -> bool {
        self.end > time || self.awaiting_result() || !self.ended(time)
    }
    pub fn result_deadline(&self) -> u64 { self.end.saturating_add(RESULT_RECOVERY_SECONDS) }
    /// 时间未知的待确认记录立即退出主动补查；达到截止秒时也视为过期。
    pub fn result_expired(&self, time: u64) -> bool {
        self.awaiting_result() && (self.end == 0 || time >= self.result_deadline())
    }
}

#[cfg(test)]
mod tests {
    use super::{set_planned_time, Record, RecordId};

    #[test]
    fn record_json_keeps_the_legacy_field_order_and_omits_empty_info() {
        let record = Record {
            uid: 1, room: 2, kind: "red".into(), id: 3, title: "奖品".into(),
            status: "win".into(), detail: String::new(), end: 4, updated: 5,
            info: Default::default(),
        };
        set_planned_time(RecordId::new(&record), Some(25));
        assert_eq!(
            serde_json::to_string(&record).unwrap(),
            r#"{"uid":1,"room":2,"kind":"red","id":3,"title":"奖品","status":"win","detail":"","end":4,"updated":5}"#
        );
        assert_eq!(serde_json::from_str::<Record>(r#"{"uid":1,"room":2,"kind":"red","id":3,"title":"奖品","status":"win","detail":"","end":4,"updated":5}"#).unwrap(), record);
        assert_eq!(record.planned_time(), Some(25));
        set_planned_time(RecordId::new(&record), None);
        assert_eq!(record.planned_time(), None);
    }

    #[test]
    fn legacy_kind_never_reads_the_same_key_anchor_schedule() {
        let mut anchor = Record {
            uid: 1, room: 2, kind: "anchor".into(), id: 3, title: "奖品".into(),
            status: "found".into(), detail: String::new(), end: 100, updated: 5,
            info: Default::default(),
        };
        anchor.updated = 5;
        set_planned_time(RecordId::new(&anchor), Some(25));
        let legacy = Record { kind: "legacy".into(), ..anchor.clone() };
        assert_eq!(anchor.planned_time(), Some(25));
        assert_eq!(legacy.planned_time(), None, "遗留类型不能误读同编号天选的计划");
        set_planned_time(RecordId::new(&anchor), None);
    }
}
