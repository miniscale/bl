//! Optional allow/deny rules for automatic red packet participation.
//! The scope is intentionally separate from official eligibility checks.
use crate::{medal::SharedMedals, ui_layout::RoomLabel};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    All,
    HasMedal,
    LitMedal,
    SavedMedal,
    Rooms,
    Groups,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub mode: Mode,
    #[serde(default)]
    pub rooms: Vec<u64>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub excluded_rooms: Vec<u64>,
    #[serde(default)]
    pub excluded_groups: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    Unknown,
}

impl Scope {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    pub fn validate(&mut self) -> anyhow::Result<()> {
        for ids in [&mut self.rooms, &mut self.excluded_rooms] {
            ids.sort_unstable();
            ids.dedup();
            anyhow::ensure!(ids.iter().all(|id| *id > 0), "红包范围房间号必须大于0");
            anyhow::ensure!(ids.len() <= 1000, "红包范围最多包含1000个房间");
        }
        for names in [&mut self.groups, &mut self.excluded_groups] {
            anyhow::ensure!(
                names
                    .iter()
                    .all(|name| !name.trim().is_empty() && name.trim() == name),
                "红包范围分组名不能为空或含首尾空格"
            );
            names.sort();
            names.dedup();
            anyhow::ensure!(
                names
                    .iter()
                    .all(|name| name.chars().count() <= 16 && !name.chars().any(char::is_control)),
                "红包范围分组名无效"
            );
            anyhow::ensure!(names.len() <= 100, "红包范围最多包含100个分组");
        }
        Ok(())
    }

    /// Resolve by configured source and its confirmed canonical room id. Medal modes require
    /// the current account's online wall snapshot; unknown/stale data fails closed.
    pub fn decide(
        &self,
        source: u64,
        canonical: u64,
        anchor: u64,
        uid: u64,
        wall: &SharedMedals,
        labels: &BTreeMap<u64, RoomLabel>,
        identities: &HashMap<u64, (u64, u64)>,
        now: u64,
    ) -> Decision {
        let room_match = |list: &[u64]| {
            list.binary_search(&source).is_ok()
                || (canonical > 0 && list.binary_search(&canonical).is_ok())
        };
        let in_group = |id: &u64, list: &[String]| {
            labels
                .get(id)
                .is_some_and(|label| list.binary_search(&label.group).is_ok())
        };
        if room_match(&self.excluded_rooms) || in_group(&source, &self.excluded_groups) {
            return Decision::Deny;
        }
        // 已核实的短号和规范号任一被排除时，不能从另一个配置来源重复准入。
        if (!self.excluded_rooms.is_empty() || !self.excluded_groups.is_empty())
            && identities.iter().any(|(id, &pair)| {
                pair == (canonical, anchor)
                    && (self.excluded_rooms.binary_search(id).is_ok()
                        || in_group(id, &self.excluded_groups))
            })
        {
            return Decision::Deny;
        }
        if self.mode == Mode::All {
            return Decision::Allow;
        }
        if self.mode == Mode::Rooms {
            return if room_match(&self.rooms) {
                Decision::Allow
            } else {
                Decision::Deny
            };
        }
        if self.mode == Mode::Groups {
            return if in_group(&source, &self.groups) {
                Decision::Allow
            } else {
                Decision::Deny
            };
        }
        let Ok(state) = wall.try_lock() else {
            return Decision::Unknown;
        };
        if uid == 0
            || state.uid != uid
            || anchor == 0
            || state.refreshed_at == 0
            || now < state.refreshed_at
            || crate::medal::beijing_day(now) != crate::medal::beijing_day(state.refreshed_at)
        {
            return Decision::Unknown;
        }
        let Some(medal) = state
            .medals
            .iter()
            .find(|medal| medal.anchor == anchor && anchor > 0)
        else {
            return Decision::Deny;
        };
        match self.mode {
            Mode::HasMedal => Decision::Allow,
            Mode::LitMedal => match medal.lit {
                Some(true) => Decision::Allow,
                Some(false) => Decision::Deny,
                None => Decision::Unknown,
            },
            Mode::SavedMedal if state.cache_read_failed => Decision::Unknown,
            Mode::SavedMedal => match state.saved_selection.as_ref() {
                Some(saved) if saved.contains(&anchor) => Decision::Allow,
                Some(_) => Decision::Deny,
                None => Decision::Unknown,
            },
            _ => Decision::Deny,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_allow_all_and_exclusions_win() {
        let wall = SharedMedals::default();
        let labels = Default::default();
        let identities = HashMap::new();
        assert_eq!(
            Scope::default().decide(1, 2, 3, 7, &wall, &labels, &identities, 100),
            Decision::Allow
        );
        let scope = Scope {
            excluded_rooms: vec![1],
            ..Default::default()
        };
        assert_eq!(
            scope.decide(1, 2, 3, 7, &wall, &labels, &identities, 100),
            Decision::Deny
        );
    }
    #[test]
    fn restricted_medal_scope_fails_closed_without_fresh_account_data() {
        let wall = SharedMedals::default();
        let scope = Scope {
            mode: Mode::LitMedal,
            ..Default::default()
        };
        let check =
            |uid, now| scope.decide(1, 2, 3, uid, &wall, &BTreeMap::new(), &HashMap::new(), now);
        assert_eq!(check(7, 100), Decision::Unknown);
        {
            let mut state = wall.lock().unwrap();
            state.uid = 7;
            state.refreshed_at = 50;
            state.medals.push(crate::medal::Medal {
                anchor: 3,
                lit: Some(true),
                ..Default::default()
            });
        }
        assert_eq!(check(7, 100), Decision::Allow);
        assert_eq!(check(8, 100), Decision::Unknown);
        assert_eq!(check(7, 86500), Decision::Unknown);
        wall.lock().unwrap().medals[0].lit = None;
        assert_eq!(check(7, 100), Decision::Unknown);
    }
}
