//! 工作台只筛选当前快照。展示和筛选共用同一份状态，操作始终保留原始房间号。
use crate::model::RoomSnapshot;
use serde::{Deserialize, Serialize};

// 将接口数字归一为界面状态。快照缺少直播状态时显示待确认，与明确未开播分开处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Live {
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

// 连接标签由监控运行状态和快照共同推导；轮询并不等于直播中，也不代表弹幕连接已建立。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Connection {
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

// 两项都是可选条件，None 表示不过滤该维度；结构可直接写入本机界面偏好。
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct RoomFilter {
    pub live: Option<Live>,
    pub connection: Option<Connection>,
}

/// 延迟绘制只需保存原快照下标和筛选时的状态，无需克隆房间名和标题。
pub(super) struct RoomRow {
    pub index: usize,
    pub live: Live,
    pub connection: Connection,
}

/// 按配置顺序原位更新，仅复制变化的快照。后台暂时缺行时清除包括 UID 和开播时间在内的旧状态。
pub(super) fn sync_rooms(rows: &mut Vec<RoomSnapshot>, ids: &[u64], rooms: &[RoomSnapshot]) -> bool {
    let mut changed = rows.len() != ids.len();
    rows.resize_with(ids.len(), RoomSnapshot::default);
    let ordered = ids.iter().copied().eq(rooms.iter().map(|room| room.source));
    let index = (!ordered).then(|| rooms.iter().map(|room| (room.source, room))
        .collect::<std::collections::HashMap<_, _>>());
    for (i, (row, &id)) in rows.iter_mut().zip(ids).enumerate() {
        let pending = RoomSnapshot { source: id, id, ..Default::default() };
        let next = match &index {
            None => &rooms[i],
            Some(index) => index.get(&id).copied().unwrap_or(&pending),
        };
        if row != next {
            row.clone_from(next);
            changed = true;
        }
    }
    changed
}

impl RoomFilter {
    pub(super) fn active(self, search: &str) -> bool {
        self != Self::default() || !search.trim().is_empty()
    }

    /// 直播状态、连接状态和关键词须同时匹配。返回行保持快照顺序，筛选不会改变监控范围。
    pub(super) fn rows(self, rooms: &[RoomSnapshot], running: bool, search: &str) -> Vec<RoomRow> {
        rooms
            .iter()
            .enumerate()
            .filter_map(self.matcher(running, search))
            .collect()
    }

    // 侧栏以当前配置为全集计数，排除已移除房间；尚未收到快照的房间补成待确认占位再统一匹配。
    // 无筛选直接返回配置数量，避免后台快照尚未追上配置时出现“房间数忽多忽少”。
    pub(super) fn count_configured(
        self,
        ids: impl Iterator<Item = u64>,
        rooms: &[RoomSnapshot],
        running: bool,
        search: &str,
    ) -> usize {
        if !self.active(search) {
            return ids.count();
        }
        let by_id: std::collections::HashMap<_, _> =
            rooms.iter().map(|room| (room.source, room)).collect();
        let matches = self.matcher(running, search);
        ids
            .enumerate()
            .filter_map(|(index, id)| {
                let pending = RoomSnapshot {
                    source: id,
                    id,
                    ..Default::default()
                };
                matches((index, by_id.get(&id).copied().unwrap_or(&pending)))
            })
            .count()
    }

    // 查询规范化只做一次，闭包同时服务实际行和侧栏计数，确保状态推导与搜索口径一致。
    // 返回的 index 属于调用者输入序列；占位计数路径仅使用是否匹配，不将这个索引用于渲染。
    pub(crate) fn matcher(
        self,
        running: bool,
        search: &str,
    ) -> impl Fn((usize, &RoomSnapshot)) -> Option<RoomRow> {
        let query = search.trim().to_lowercase();
        let exact_source = query.strip_prefix('#').and_then(|id| id.parse::<u64>().ok()).filter(|id| *id > 0);
        let numeric = !query.is_empty() && query.bytes().all(|b| b.is_ascii_digit());
        move |(index, snapshot)| {
            let live = match snapshot.live {
                Some(1) => Live::Streaming,
                Some(2) => Live::Replay,
                Some(_) => Live::Offline,
                None => Live::Unknown,
            };
            // 暂停监控后仍可展示上次的直播状态，连接标签则优先显示已暂停。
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
            // 纯数字也可能是昵称或标题的一部分，因此额外匹配配置房间号和实际房间号，仍保留文本匹配。
            let matches = if let Some(source) = exact_source { snapshot.source == source } else { query.is_empty()
                || (numeric
                    && (snapshot.source.to_string().contains(&query)
                        || (snapshot.id != snapshot.source
                            && snapshot.id.to_string().contains(&query))))
                || snapshot.name.to_lowercase().contains(&query)
                || snapshot.title.to_lowercase().contains(&query) };
            matches.then_some(RoomRow {
                index,
                live,
                connection,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_source_ignores_similar_titles_and_canonical_ids() {
        let mut rooms = sample();
        rooms[1].title = "#631".into();
        rooms[2].id = 631;
        let rows = RoomFilter::default().rows(&rooms, false, " #631 ");
        assert_eq!(rows.len(), 1);
        assert_eq!(rooms[rows[0].index].source, 631);
    }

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
    fn sync_only_replaces_changed_rows_and_clears_missing_metadata() {
        let mut rooms = sample();
        rooms[0].name = "主播".into();
        rooms[4].anchor = 42;
        rooms[4].live_time = Some("10:00".into());
        let ids = rooms.each_ref().map(|room| room.source);
        let mut rows = vec![];
        assert!(sync_rooms(&mut rows, &ids, &rooms));
        let name = rows[0].name.as_ptr();
        rooms[1].connected = true;
        assert!(sync_rooms(&mut rows, &ids, &rooms));
        assert_eq!(name, rows[0].name.as_ptr());
        assert_eq!(rows, rooms);
        assert!(sync_rooms(&mut rows, &ids, &rooms[..4]));
        assert_eq!(rows[4], RoomSnapshot { source: 1004, id: 1004, ..Default::default() });
        rooms.swap(0, 1);
        assert!(!sync_rooms(&mut rows, &ids, &rooms[..4]));
        assert!(sync_rooms(&mut rows, &[], &rooms));
        assert!(rows.is_empty());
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
        assert_eq!(
            rooms[filter.rows(&rooms, true, "100")[0].index].source,
            1004
        );
        assert_eq!(
            RoomFilter::default().rows(&rooms, true, "").len(),
            rooms.len()
        );
    }

    #[test]
    fn sidebar_matches_dashboard_with_missing_and_removed_rooms() {
        let mut rooms = sample();
        let ids = [631, 1001, 2000];
        let mut dashboard = [
            rooms[0].clone(),
            rooms[1].clone(),
            RoomSnapshot {
                source: 2000,
                id: 2000,
                ..Default::default()
            },
        ];
        let mut filter = RoomFilter::default();
        let check = |filter: RoomFilter,
                     rooms: &[RoomSnapshot],
                     dashboard: &[RoomSnapshot],
                     running,
                     search,
                     expected| {
            assert_eq!(filter.rows(dashboard, running, search).len(), expected);
            assert_eq!(
                filter.count_configured(ids.iter().copied(), rooms, running, search),
                expected
            );
        };
        check(filter, &rooms, &dashboard, true, "", 3);
        filter.live = Some(Live::Streaming);
        filter.connection = Some(Connection::Polling);
        check(filter, &rooms, &dashboard, true, "100", 1);
        check(filter, &rooms, &dashboard, false, "100", 0);
        rooms[1].live = Some(0);
        dashboard[1].live = Some(0);
        check(filter, &rooms, &dashboard, true, "100", 0);
        filter.live = Some(Live::Unknown);
        filter.connection = Some(Connection::Pending);
        check(filter, &rooms, &dashboard, true, "2000", 1);
        check(RoomFilter::default(), &rooms, &dashboard, true, "  ", 3);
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
