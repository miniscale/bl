//! 直播列表和勋章墙共用的只读工作集投影。活动键用于定位记录，不作为参与或资格证据。
use crate::{
    lottery_info::{battery_value, PersonalAmount, PrizeQuality},
    record::{Record, RecordId},
};
use std::collections::HashMap;

#[derive(Default, Debug)]
pub(crate) struct ActivityIndex {
    rooms: HashMap<u64, RoomActivity>,
    next_change: u64,
}

#[derive(Default, Debug)]
pub(crate) struct RoomActivity {
    pub(crate) red: usize,
    pub(crate) anchor: usize,
    /// 尚未提交，含仅监控和策略跳过；不等于有资格参与。
    pub(crate) unjoined_red: usize,
    pub(crate) next_end: u64,
    pub(crate) joined_today: usize,
    pub(crate) wins_today: usize,
    /// 百分之一电池，仅计明确标注单位的本人红包中奖项。
    pub(crate) battery_today: u64,
    /// 最近开奖的活动在前，同秒按完整键排序。
    pub(crate) active: Vec<RecordId>,
}

// 不能将本地日简单按 86400 秒切分，夏令时切换日可能只有 23 小时。
fn day_bounds(now: u64, zone: &jiff::tz::TimeZone) -> Option<(u64, u64)> {
    let ts = jiff::Timestamp::from_second(now.try_into().ok()?).ok()?;
    let today = zone.to_datetime(ts).date();
    let midnight = |date: jiff::civil::Date| {
        zone.to_timestamp(date.at(0, 0, 0, 0))
            .ok()
            .map(|t| t.as_second().max(0) as u64)
    };
    Some((midnight(today)?, midnight(today.tomorrow().ok()?)?))
}

impl ActivityIndex {
    pub(crate) fn build(rows: &[Record], uid: u64, now: u64) -> Self {
        let day = day_bounds(now, &jiff::tz::TimeZone::system());
        let mut index = Self {
            rooms: HashMap::new(),
            next_change: day.map_or_else(|| now.saturating_add(60), |(_, end)| end),
        };
        if uid == 0 {
            return index;
        }

        // 工作集通常已按键唯一；若有重放，不能把已开奖的一条和旧的进行中记录同时显示。
        let mut latest: HashMap<RecordId, &Record> = HashMap::new();
        for row in rows {
            if row.uid != uid
                || row.room == 0
                || row.id == 0
                || !matches!(row.kind.as_str(), "red" | "anchor")
            {
                continue;
            }
            let current = latest.entry(RecordId::new(row)).or_insert(row);
            if (row.updated, row.terminal()) > (current.updated, current.terminal()) {
                *current = row;
            }
        }
        for (&key, &row) in &latest {
            let status = row.status.as_str();
            if matches!(status, "joined" | "win" | "lose")
                && row.updated != 0
                && day.is_some_and(|(start, end)| (start..end).contains(&row.updated))
            {
                if row.updated > now {
                    index.next_change = index.next_change.min(row.updated);
                } else {
                    let room = index.rooms.entry(key.room).or_default();
                    room.joined_today += 1;
                    if status == "win" {
                        room.wins_today += 1;
                        if key.red && row.info.prize_quality == PrizeQuality::Amount {
                            if let Some(PersonalAmount::Battery(amount)) = row.info.personal_amount
                            {
                                room.battery_today = room.battery_today.saturating_add(amount);
                            }
                        }
                    }
                }
            }
            // 排除无开奖时间的发现提示、已开奖但还在补查的记录、未知状态和提前终结项。
            if row.end <= now
                || !matches!(
                    status,
                    "found" | "skipped" | "rejected" | "uncertain" | "joined"
                )
            {
                continue;
            }
            if key.red {
                if let Some(start) = row.info.red_start_at.filter(|&start| start > now) {
                    if start < row.end {
                        index.next_change = index.next_change.min(start);
                    }
                    continue;
                }
            }
            let room = index.rooms.entry(key.room).or_default();
            room.active.push(key);
            if key.red {
                room.red += 1;
                room.unjoined_red += usize::from(matches!(status, "found" | "skipped"));
            } else {
                room.anchor += 1;
            }
            if room.next_end == 0 || row.end < room.next_end {
                room.next_end = row.end;
            }
            let change = if row.end - now > 60 {
                row.end - 60
            } else {
                row.end
            };
            index.next_change = index.next_change.min(change);
        }
        for room in index.rooms.values_mut() {
            room.active
                .sort_unstable_by_key(|key| (latest[key].end, *key));
        }
        index
    }

    pub(crate) fn get(&self, room: u64) -> Option<&RoomActivity> {
        self.rooms.get(&room)
    }

    /// 绝对 Unix 秒。中间的倒计时只需重绘文字，不必逐秒重建索引。
    pub(crate) fn next_change(&self) -> u64 {
        self.next_change
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (u64, &RoomActivity)> {
        self.rooms.iter().map(|(&room, activity)| (room, activity))
    }
}

impl RoomActivity {
    pub(crate) fn label(&self, now: u64) -> String {
        let left = self.next_end.saturating_sub(now);
        if left == 0 {
            return String::new();
        }
        let kinds = match (self.red, self.anchor) {
            (0, n) => format!("天选{n}"),
            (n, 0) => format!("红包{n}"),
            (r, a) => format!("红包{r} 天选{a}"),
        };
        format!("{kinds} {:02}:{:02}", left / 60, left % 60)
    }

    pub(crate) fn summary(&self, now: u64) -> String {
        let activity = if self.next_end > now {
            format!(
                "{}（最近开奖倒计时） · 未提交红包 {} 个（含跳过）",
                self.label(now),
                self.unjoined_red
            )
        } else {
            "暂无已知进行中活动".into()
        };
        format!("{activity}\n今日确认参与 {} 次 · 中奖 {} 次 · 本人已确认所得 {}（不含奖池总价值）\n仅统计当前账号的本地工作集，按本机今日最后更新时间汇总，非完整历史。",
            self.joined_today, self.wins_today, battery_value(self.battery_today))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: u64, status: &str, end: u64) -> Record {
        Record {
            uid: 7,
            room: 8,
            id,
            kind: "red".into(),
            status: status.into(),
            title: String::new(),
            end,
            updated: 100,
            detail: String::new(),
            info: Default::default(),
        }
    }

    #[test]
    fn only_known_open_activities_are_linked_by_full_identity() {
        let rows = [
            row(1, "found", 170),
            row(2, "skipped", 150),
            row(3, "uncertain", 165),
            row(4, "rejected", 166),
            row(5, "joined", 167),
            row(6, "ended", 140),
            row(7, "found", 0),
            row(8, "found", 100),
            row(9, "other", 105),
            row(1, "found", 170),
            Record {
                kind: "anchor".into(),
                ..row(1, "found", 120)
            },
            Record {
                kind: "legacy".into(),
                ..row(1, "found", 101)
            },
            Record {
                uid: 9,
                ..row(1, "found", 101)
            },
            Record {
                room: 0,
                ..row(1, "found", 102)
            },
        ];
        let index = ActivityIndex::build(&rows, 7, 100);
        assert_eq!(index.iter().count(), 1);
        let room = index.get(8).unwrap();
        assert_eq!(
            (room.red, room.anchor, room.unjoined_red, room.active.len()),
            (5, 1, 2, 6)
        );
        assert!(!room.active[0].red);
        assert_eq!(room.label(100), "红包5 天选1 00:20");
        assert_eq!(index.next_change(), 105);
        assert_eq!(ActivityIndex::build(&rows, 0, 100).iter().count(), 0);
    }

    #[test]
    fn refreshes_on_start_last_minute_and_expiration() {
        let mut packet = row(1, "found", 220);
        packet.info.red_start_at = Some(120);
        let rows = [packet];
        let early = ActivityIndex::build(&rows, 7, 100);
        assert!(early.get(8).is_none());
        assert_eq!(early.next_change(), 120);
        assert_eq!(ActivityIndex::build(&rows, 7, 120).next_change(), 160);
        assert_eq!(ActivityIndex::build(&rows, 7, 160).next_change(), 220);
        assert!(ActivityIndex::build(&rows, 7, 220).get(8).is_none());
    }

    #[test]
    fn daily_totals_require_confirmed_personal_prizes_and_reset_at_midnight() {
        let mut win = row(1, "win", 110);
        win.info.total_price = Some(99999);
        win.info.personal_amount = Some(PersonalAmount::Battery(123));
        win.info.prize_quality = PrizeQuality::Amount;
        let mut inferred = Record {
            id: 2,
            ..win.clone()
        };
        inferred.info.prize_quality = PrizeQuality::InferredBattery;
        let mut gift = Record {
            id: 3,
            ..win.clone()
        };
        gift.info.personal_amount = Some(PersonalAmount::Gift(50));
        let rows = [
            row(1, "found", 110),
            win,
            inferred,
            gift,
            row(4, "lose", 90),
            row(5, "uncertain", 90),
        ];
        let index = ActivityIndex::build(&rows, 7, 100);
        let room = index.get(8).unwrap();
        assert_eq!(
            (room.joined_today, room.wins_today, room.battery_today),
            (4, 3, 123)
        );
        assert_eq!(room.next_end, 0);
        assert!(room.summary(100).contains("1.23 电池"));
        assert!(ActivityIndex::build(&rows, 7, index.next_change())
            .get(8)
            .is_none());
    }

    #[test]
    fn local_day_respects_daylight_saving() {
        let zone = jiff::tz::TimeZone::get("America/New_York").unwrap();
        let (start, end) = day_bounds(1_710_072_000, &zone).unwrap();
        assert_eq!(end - start, 23 * 3600);
    }
}
