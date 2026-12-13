//! 工作台只筛选当前快照。展示和筛选共用同一份状态，操作始终保留原始房间号。
use crate::model::RoomSnapshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Live {
    Streaming,
    Replay,
    Offline,
    Unknown,
}

impl Live {
    pub const ALL: [Self; 4] = [Self::Streaming, Self::Replay, Self::Offline, Self::Unknown];

    pub fn label(self) -> &'static str {
        match self {
            Self::Streaming => "直播中",
            Self::Replay => "轮播中",
            Self::Offline => "未开播",
            Self::Unknown => "待确认",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Connection {
    Listening,
    Polling,
    Pending,
    Paused,
}

impl Connection {
    pub const ALL: [Self; 4] = [Self::Listening, Self::Polling, Self::Pending, Self::Paused];

    pub fn label(self) -> &'static str {
        match self {
            Self::Listening => "监听中",
            Self::Polling => "轮询中",
            Self::Pending => "待检查",
            Self::Paused => "已暂停",
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct RoomFilter {
    pub live: Option<Live>,
    pub connection: Option<Connection>,
}

/// 延迟绘制只需保存原快照下标和筛选时的状态，无需克隆房间名和标题。
pub(super) struct RoomRow {
    pub index: usize,
    pub live: Live,
    pub connection: Connection,
}

impl RoomFilter {
    pub fn rows(
        self,
        rooms: &[RoomSnapshot],
        running: bool,
        search: &str,
    ) -> Vec<RoomRow> {
        let query = search.trim().to_lowercase();
        let numeric = !query.is_empty() && query.bytes().all(|b| b.is_ascii_digit());
        rooms
            .iter()
            .enumerate()
            .filter_map(|(index, snapshot)| {
                let live = match snapshot.live {
                    Some(1) => Live::Streaming,
                    Some(2) => Live::Replay,
                    Some(_) => Live::Offline,
                    None => Live::Unknown,
                };
                let connection = if !running {
                    Connection::Paused
                } else if snapshot.connected {
                    Connection::Listening
                } else if snapshot.live.is_none() {
                    Connection::Pending
                } else {
                    Connection::Polling
                };
                if self.live.is_some_and(|selected| selected != live)
                    || self
                        .connection
                        .is_some_and(|selected| selected != connection)
                {
                    return None;
                }
                let matches = query.is_empty()
                    || (numeric
                        && (snapshot.source.to_string().contains(&query)
                            || (snapshot.id != snapshot.source
                                && snapshot.id.to_string().contains(&query))))
                    || snapshot.name.to_lowercase().contains(&query)
                    || snapshot.title.to_lowercase().contains(&query);
                matches.then_some(RoomRow {
                    index,
                    live,
                    connection,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> [RoomSnapshot; 5] {
        [
            (631, 41682, Some(1), true),
            (1001, 1001, Some(1), false),
            (1002, 1002, Some(2), false),
            (1003, 1003, Some(0), false),
            (1004, 1004, None, false),
        ]
        .map(|(source, id, live, connected)| RoomSnapshot {
            source,
            id,
            live,
            connected,
            ..Default::default()
        })
    }

    #[test]
    fn unfiltered_rows_keep_order_and_display_states() {
        let rooms = sample();
        let rows = RoomFilter::default().rows(&rooms, true, "  \t");
        let displayed: Vec<_> = rows
            .iter()
            .map(|r| (rooms[r.index].source, r.live.label(), r.connection.label()))
            .collect();
        assert_eq!(
            displayed,
            [
                (631, "直播中", "监听中"),
                (1001, "直播中", "轮询中"),
                (1002, "轮播中", "轮询中"),
                (1003, "未开播", "轮询中"),
                (1004, "待确认", "待检查"),
            ]
        );
    }

    #[test]
    fn search_matches_both_ids_name_and_title_but_keeps_configured_identity() {
        let mut rooms = sample();
        rooms[0].name = "星汐Seki".into();
        rooms[0].title = "今晚 Live 648".into();
        for query in ["63", "1682", "星汐", "  seKI  ", "今晚 live", "648"] {
            let rows = RoomFilter::default().rows(&rooms, true, query);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rooms[rows[0].index].source, 631);
        }
        assert!(RoomFilter::default()
            .rows(&rooms, true, "正在读取")
            .is_empty());
    }

    #[test]
    fn combined_filters_follow_snapshot_changes_and_reset_to_all() {
        let mut rooms = sample();
        let filter = RoomFilter {
            live: Some(Live::Streaming),
            connection: Some(Connection::Polling),
        };
        let rows = filter.rows(&rooms, true, "100");
        assert_eq!(rows.len(), 1);
        assert_eq!(rooms[rows[0].index].source, 1001);
        assert!(filter.rows(&rooms, true, "631").is_empty());
        rooms[1].connected = true;
        assert!(filter.rows(&rooms, true, "100").is_empty());
        rooms[4].live = Some(1);
        assert_eq!(rooms[filter.rows(&rooms, true, "100")[0].index].source, 1004);
        assert_eq!(
            RoomFilter::default().rows(&rooms, true, "").len(),
            rooms.len()
        );
    }

    #[test]
    fn pause_overrides_old_socket_state_and_unchecked_rooms() {
        let rooms = sample();
        let filter = RoomFilter {
            connection: Some(Connection::Paused),
            ..Default::default()
        };
        assert!(filter.rows(&rooms, true, "").is_empty());
        assert_eq!(filter.rows(&rooms, false, "").len(), rooms.len());
        assert!(filter.rows(&[], false, "").is_empty());
    }
}
