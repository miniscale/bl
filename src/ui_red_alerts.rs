//! 本地红包订阅只读当前活动，沿用通知渠道，不触发网络查询或调整参与资格。
use super::*;
use crate::{
    notification::{Kind, Notice},
    record::RecordId,
    ui_layout::RedAlertPreferences as Rules,
};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
};

#[derive(Default)]
pub(in crate::ui) struct AlertState {
    // 到开奖前保留，短暂切页、过滤或暂停不重复推送。
    seen: HashMap<RecordId, (u64, bool)>,
}

fn local_minute() -> u16 {
    let now = jiff::tz::TimeZone::system().to_datetime(jiff::Timestamp::now());
    now.hour() as u16 * 60 + now.minute() as u16
}

fn quiet(range: Option<(u16, u16)>, minute: u16) -> bool {
    match range {
        None => false,
        Some((a, b)) if a < b => (a..b).contains(&minute),
        Some((a, b)) => minute >= a || minute < b,
    }
}

fn selected(p: &Preferences, sources: &[u64], snapshots: &[RoomSnapshot]) -> HashSet<u64> {
    let rules = &p.red_alerts;
    let ids: HashSet<_> = rules.rooms.iter().copied().collect();
    let aliases: HashMap<_, _> = snapshots
        .iter()
        .filter(|r| r.id != 0)
        .map(|r| (r.source, r.id))
        .collect();
    sources
        .iter()
        .filter_map(|&source| {
            let room = aliases.get(&source).copied().unwrap_or(source);
            (ids.is_empty() && rules.groups.is_empty()
                || ids.contains(&source)
                || ids.contains(&room)
                || p.room_labels.get(&source).is_some_and(|label| {
                    !label.group.is_empty() && rules.groups.contains(&label.group)
                }))
            .then_some(room)
        })
        .collect()
}

impl AlertState {
    fn due(&mut self, key: RecordId, end: u64, now: u64, seconds: u64) -> bool {
        if end <= now {
            return false;
        }
        let near = end - now <= seconds;
        match self.seen.get_mut(&key) {
            None => {
                self.seen.insert(key, (end, near));
                true
            }
            Some((expires, sent)) => {
                *expires = end;
                let due = near && !*sent;
                *sent |= near;
                due
            }
        }
    }
}

fn parse_time(s: &str) -> Result<u16> {
    let (h, m) = s
        .trim()
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("时间格式为 HH:MM"))?;
    let h: u16 = h.parse()?;
    let m: u16 = m.parse()?;
    ensure!(h < 24 && m < 60, "时间超出范围");
    Ok(h * 60 + m)
}

fn parse(enabled: bool, values: &[String]) -> Result<Rules> {
    let mut rooms = BTreeSet::new();
    for token in values[0]
        .split([',', '，', ' '])
        .filter(|s| !s.trim().is_empty())
    {
        let id = token
            .trim()
            .parse::<u64>()
            .map_err(|_| anyhow::anyhow!("房间号必须为正整数"))?;
        ensure!(id != 0, "房间号不能为 0");
        rooms.insert(id);
    }
    let groups = values[1]
        .split(['，', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    ensure!(
        groups
            .iter()
            .all(|g| g.chars().count() <= 16 && !g.contains(char::is_control)),
        "分组名最多 16 字"
    );
    ensure!(
        values[0].trim().is_empty() || !rooms.is_empty(),
        "请输入房间号或清空范围"
    );
    ensure!(
        values[1].trim().is_empty() || !groups.is_empty(),
        "请输入分组名或清空范围"
    );
    let price = values[2].trim();
    ensure!(
        !price.is_empty() && price != ".",
        "请输入最低奖池，0 表示不限"
    );
    let (whole, fraction) = price.split_once('.').unwrap_or((price, ""));
    ensure!(
        fraction.len() <= 2 && fraction.bytes().all(|b| b.is_ascii_digit()),
        "奖池最多两位小数"
    );
    let minimum_pool = format!("{whole}{fraction:0<2}")
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("请输入非负奖池价值"))?;
    let ending_seconds = values[3]
        .trim()
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("临期秒数必须为非负整数"))?;
    let quiet_minutes = if values[4].trim().is_empty() {
        None
    } else {
        let (a, b) = values[4]
            .split_once('-')
            .ok_or_else(|| anyhow::anyhow!("免打扰格式为 23:00-07:00"))?;
        let range = (parse_time(a)?, parse_time(b)?);
        ensure!(range.0 != range.1, "起止时间不能相同");
        Some(range)
    };
    Ok(Rules {
        enabled,
        rooms: rooms.into_iter().collect(),
        groups: groups.into_iter().collect(),
        minimum_pool,
        ending_seconds,
        quiet_minutes,
    })
}

impl LotteryApp {
    pub(in crate::ui) fn allow_red_alert(&self, notice: &Notice) -> bool {
        let Kind::RedDiscovery(key) = notice.kind else {
            return true;
        };
        let rules = &self.ui_preferences.red_alerts;
        if !notice.is_red_alert() {
            return !rules.enabled;
        }
        if !rules.enabled
            || self.account_client.cached_uid() != Some(key.uid)
            || quiet(rules.quiet_minutes, local_minute())
        {
            return false;
        }
        let view = self.shared.lock().unwrap();
        view.running
            && selected(&self.ui_preferences, &self.config.rooms, &view.rooms).contains(&key.room)
            && key.find(&view.records).is_some_and(|r| {
                !r.terminal()
                    && r.end > crate::model::now()
                    && r.info.total_price.unwrap_or(0) >= rules.minimum_pool
            })
    }

    pub(in crate::ui) fn tick_red_alerts(&mut self, _cx: &mut Context<Self>) {
        let rules = &self.ui_preferences.red_alerts;
        if !rules.enabled || self.preview || self.exiting {
            return;
        }
        let now = crate::model::now();
        let silent = quiet(rules.quiet_minutes, local_minute());
        let mut view = self.shared.lock().unwrap();
        view.notifications
            .retain(|n| !matches!(n.kind, Kind::RedDiscovery(_)) || (n.is_red_alert() && !silent));
        self.red_alert_state.seen.retain(|_, (end, _)| *end > now);
        let Some(uid) = self.account_client.cached_uid() else {
            return;
        };
        if !view.running || !self.activity.iter().any(|(_, a)| a.red > 0) {
            return;
        }
        let rooms = selected(&self.ui_preferences, &self.config.rooms, &view.rooms);
        let active: HashSet<_> = self
            .activity
            .iter()
            .filter(|(room, a)| rooms.contains(room) && a.red != 0)
            .flat_map(|(_, a)| a.active.iter().copied())
            .filter(|k| k.red && k.uid == uid)
            .collect();
        let mut due = Vec::new();
        for record in &view.records {
            let key = RecordId::new(record);
            if !active.contains(&key)
                || record.terminal()
                || record.info.total_price.unwrap_or(0) < rules.minimum_pool
            {
                continue;
            }
            if self
                .red_alert_state
                .due(key, record.end, now, rules.ending_seconds)
                && !silent
            {
                due.push((record.end, key, record.info.total_price));
            }
        }
        due.sort_unstable();
        let Some(&(end, key, _)) = due.first() else {
            return;
        };
        let title = if end - now <= rules.ending_seconds {
            "红包即将结束"
        } else {
            "发现红包"
        };
        let body = due
            .iter()
            .take(4)
            .map(|(end, key, pool)| {
                let pool = pool
                    .map(crate::lottery_info::battery_value)
                    .unwrap_or_else(|| "未记录".into());
                format!("房间 {} · 奖池 {} · 余 {} 秒", key.room, pool, end - now)
            })
            .collect::<Vec<_>>()
            .join("；");
        crate::notification::enqueue_red_alert(
            &mut view,
            &self.config,
            key,
            end,
            &format!("{title} · 共 {} 个", due.len()),
            &body,
        );
    }

    pub(super) fn open_red_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let rules = &self.ui_preferences.red_alerts;
        let enabled = Rc::new(Cell::new(rules.enabled));
        let error = Rc::new(RefCell::new(String::new()));
        let scroll = ScrollHandle::new();
        let labels = [
            "房间号（逗号分隔）",
            "分组名（逗号分隔）",
            "最低奖池（电池，0 不限）",
            "临期提前秒数（0 关闭）",
            "本地免打扰（如 23:00-07:00，留空关闭）",
        ];
        let inputs = [
            rules
                .rooms
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(","),
            rules.groups.join(","),
            format!(
                "{}.{:02}",
                rules.minimum_pool / 100,
                rules.minimum_pool % 100
            ),
            rules.ending_seconds.to_string(),
            rules
                .quiet_minutes
                .map(|(a, b)| format!("{:02}:{:02}-{:02}:{:02}", a / 60, a % 60, b / 60, b % 60))
                .unwrap_or_default(),
        ]
        .map(|value| cx.new(|cx| InputState::new(window, cx).default_value(value)));
        window.open_dialog(cx,move |dialog,window,cx| {
            let toggle = enabled.clone();
            let checked = enabled.clone();
            let owner = owner.clone();
            let pending = inputs.clone();
            let problem = error.clone();
            let mut form = div().flex().flex_col().gap_2()
                .child(Checkbox::new("enable-red-alerts").label("启用定向红包提醒").checked(enabled.get()).on_change(move |v,w,_| { toggle.set(*v);w.refresh(); }))
                .child(text("开启后替代普通红包发现提醒，不影响天选和中奖。房间与分组取并集，都留空表示全部监控房间。").text_sm());
            for (label,input) in labels.iter().zip(&inputs) {
                form = form.child(text(*label).text_sm()).child(Input::new(input).aria_label(*label));
            }
            dialog.title("红包提醒").width((window.viewport_size().width * 0.92).min(px(520.)))
                .child(dialog_scroll_area("red-alert-form",&scroll,window.viewport_size().height*0.55,form))
                .when(!error.borrow().is_empty(), |d| d.child(text(error.borrow().clone()).text_color(Palette::new(cx).danger)))
                .footer(row().justify_end().child(Button::new("cancel-red-alerts").label("取消").on_click(|_,w,cx| w.close_dialog(cx)))
                    .child(Button::new("save-red-alerts").primary().label("保存").on_click(move |_,w,cx| {
                        let _ = owner.update(cx,|ui,cx| {
                            let values = pending.iter().map(|i| i.read(cx).value().to_string()).collect::<Vec<_>>();
                            let result = parse(checked.get(),&values).and_then(|rules| {
                                let mut next = ui.ui_preferences.clone();
                                next.red_alerts = rules;
                                if !ui.preview { next.save(&store::dir())?; }
                                ui.ui_preferences = next;
                                ui.shared.lock().unwrap().notifications.retain(|n| !n.is_red_alert());
                                Ok(())
                            });
                            if let Err(e) = result { *problem.borrow_mut() = format!("{e:#}"); w.refresh(); return; }
                            w.close_dialog(cx);
                            ui.report(Ok(()),"红包提醒设置已更新",cx);
                        });
                    })))
        });
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use super::*;
    #[test]
    fn directed_notifications_are_independent_of_global_discovery() {
        let key = RecordId {
            uid: 1,
            room: 2,
            red: true,
            id: 3,
        };
        let mut state = View::default();
        let mut config = Config::default();
        config.notifications_enabled = false;
        config.notify_discovery = false;
        crate::notification::enqueue_red_alert(&mut state, &config, key, u64::MAX, "发现", "");
        crate::notification::enqueue_red_alert(&mut state, &config, key, u64::MAX, "临期", "");
        assert_eq!(state.notifications.len(), 1);
        let notice = state.notifications.front().unwrap();
        assert!(notice.eligible(&config) && !notice.needs_optional_resource());
        assert_eq!(notice.title, "临期");
        config.notifications_enabled = true;
        assert_eq!(
            notice.channel(&config, true),
            crate::notification::Channel::InApp
        );
        crate::notification::enqueue_red_alert(&mut state, &config, key, 0, "过期", "");
        assert!(!state.notifications.front().unwrap().eligible(&config));
    }
    #[test]
    fn quiet_midnight_and_price_precision() {
        let rules = parse(
            true,
            &["2,2，3", "甲,乙", "1.05", "30", "23:00-07:00"].map(str::to_owned),
        )
        .unwrap();
        assert_eq!(rules.minimum_pool, 105);
        assert_eq!(rules.rooms, vec![2, 3]);
        assert!(quiet(rules.quiet_minutes, 1380));
        assert!(quiet(rules.quiet_minutes, 419));
        assert!(!quiet(rules.quiet_minutes, 420));
        assert!(!Preferences::default().red_alerts.enabled);
    }
    #[test]
    fn discovery_and_expiry_fire_once_each() {
        let mut state = AlertState::default();
        let key = RecordId {
            uid: 1,
            room: 2,
            red: true,
            id: 3,
        };
        assert!(state.due(key, 100, 20, 30));
        assert!(!state.due(key, 100, 21, 30));
        assert!(state.due(key, 100, 70, 30));
        assert!(!state.due(key, 100, 71, 30));
        assert!(!state.due(key, 100, 100, 30));
    }
}
