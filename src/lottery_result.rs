//! 接口查询、弹幕推送、已结束列表和天选中奖历史共用判奖规则。调用方负责将响应绑定到房间和场次。
//! 命中本人即可确认中奖。要确认未中，必须先确认参与，再核对整份名单。名单日志独立于账本结论。
use crate::api::text;
use crate::ledger::Record;
use crate::lottery_info::{battery_value, bounded, LotteryInfo, PersonalAmount, PrizeQuality};
use serde_json::Value;
use std::collections::HashSet;

// 上限针对一份响应里所有候选名单的行数之和。超限时整份跳过，不能截取前几千人再判断本人是否在内。
const MAX_WINNERS: usize = 5000;

#[path = "winner_list.rs"]
pub(crate) mod winner_list;

/// 引擎在结果落盘后只为首次中奖发送提醒。后续补齐个人奖品只更新明细，避免重复通知。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Won,
    PrizeUpdated,
    Lost,
}

// 同时接收无符号整数和去掉首尾空白的十进制数字串，统一限制在 2 的 53 次方减一以内，避免编号精度丢失。
fn integer(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            let digits = value.as_str()?.trim();
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            digits.parse().ok()
        })
        .filter(|n| *n <= 9_007_199_254_740_991)
}

pub(crate) fn positive(value: &Value) -> Option<u64> {
    integer(value).filter(|n| *n > 0)
}

// 两种格式都优先采用嵌套资料中的有效账号。找到后即停止，不能把同一行里冲突的编号算作两名获奖者。
fn winner_uid(user: &Value) -> Option<u64> {
    if user.is_array() {
        positive(&user[8]["uid"]).or_else(|| positive(&user[0]))
    } else {
        positive(&user["uinfo"]["uid"])
            .or_else(|| positive(&user["uid"]))
            .or_else(|| positive(&user["user_id"]))
    }
}

fn award_name(v: &Value) -> Option<&str> {
    [
        "award_name",
        "awardName",
        "gift_name",
        "giftName",
        "prize_name",
        "prizeName",
    ]
    .into_iter()
    .map(|key| text(&v[key]).trim())
    .find(|s| !s.is_empty())
}

struct PersonalPrize {
    quality: PrizeQuality,
    label: String,
    amount: Option<PersonalAmount>,
    pending_count: Option<u64>,
}

impl PersonalPrize {
    fn named(label: String) -> Self {
        Self { quality: PrizeQuality::Name, label, amount: None, pending_count: None }
    }

    fn counted(name: String, count: u64) -> Self {
        let (label, amount) = match name.as_str() {
            "电池" | "电池红包" => (battery_value(count), PersonalAmount::Battery(count)),
            "亲密度" | "亲密度红包" => (format!("{count}亲密度"), PersonalAmount::Intimacy(count)),
            _ if count > 1 => (format!("{name} ×{count}"), PersonalAmount::Gift(count)),
            _ => (name, PersonalAmount::Gift(count)),
        };
        Self { quality: PrizeQuality::Amount, label, amount: Some(amount), pending_count: None }
    }

    // 只用于本人或名单中的无奖名零号礼物。类型先到和后到使用相同的数量与单位转换。
    fn from_packet(count: u64, info: &LotteryInfo) -> Self {
        let intimacy = info.red_title() == Some("亲密度红包");
        if info.explicit_red_type {
            return Self::counted(if intimacy { "亲密度" } else { "电池" }.into(), count);
        }
        if intimacy {
            return Self { pending_count: Some(count), ..Self::counted("亲密度".into(), count) };
        }
        Self {
            quality: PrizeQuality::InferredBattery,
            label: battery_value(count),
            amount: None,
            pending_count: Some(count),
        }
    }
}

// 解析一名红包获奖者的奖品。奖池字典只按礼物编号补名称，个人数量必须来自该获奖行或它的内嵌奖项。
fn personal_prize(user: &Value, raw: &Value, info: &LotteryInfo) -> Option<PersonalPrize> {
    let tuple = user.is_array();
    let gift_id = if tuple {
        integer(&user[3])
    } else {
        integer(&user["gift_id"]).or_else(|| integer(&user["giftId"]))
    };
    let award = &user["award"];
    let name = award_name(user)
        .or_else(|| award_name(award))
        .or_else(|| {
            let value = raw["awards"].as_object()?.get(&gift_id?.to_string())?;
            award_name(value)
        })
        .unwrap_or_default();

    // 只在礼物编号为零时解释数组第六列。奖品名称优先于红包类型，缺少名称和亲密度线索时暂按电池展示。
    if tuple && gift_id == Some(0) {
        let amount = positive(&user[5]);
        if name.is_empty() {
            return amount.map(|n| PersonalPrize::from_packet(n, info)).or_else(|| {
                (info.red_title() == Some("亲密度红包")).then(|| PersonalPrize::named("亲密度".into()))
            });
        }
        if matches!(name, "亲密度" | "亲密度红包") {
            return Some(match amount {
                Some(n) => PersonalPrize::counted("亲密度".into(), n),
                None => PersonalPrize::named("亲密度".into()),
            });
        }
        if matches!(name, "电池" | "电池红包") {
            if let Some(n) = amount {
                return Some(PersonalPrize::counted(name.into(), n));
            }
        }
    }
    let name = bounded(name, 80);
    if name.is_empty() {
        return None;
    }
    // 按字段优先级只验证首个非 null 值。即使它是空字符串或格式无效，也不再挑选其他字段猜测数量。
    let count = [user, award]
        .into_iter()
        .flat_map(|part| ["gift_num", "num", "count"].map(|key| &part[key]))
        .find(|value| !value.is_null())
        .and_then(positive);
    Some(match count {
        Some(n) => PersonalPrize::counted(name, n),
        None => PersonalPrize::named(name),
    })
}

// 红包奖池可能同时有多种礼物。只按本人的礼物编号补图，不能任取奖池第一项或其他获奖者的图片。
fn personal_image(user: &Value, raw: &Value) -> Option<String> {
    use crate::lottery_info::award_image_item;
    award_image_item(user)
        .or_else(|| award_image_item(&user["award"]))
        .or_else(|| {
            let gift_id = if user.is_array() {
                integer(&user[3])
            } else {
                integer(&user["gift_id"]).or_else(|| integer(&user["giftId"]))
            }?;
            let award = raw["awards"].as_object()?.get(&gift_id.to_string())?;
            award_image_item(award)
        })
}

fn lists<'a>(kind: &str, raw: &'a Value) -> impl Iterator<Item = &'a Vec<Value>> + Clone {
    let keys: &'static [&str] = match kind {
        "red" => &["winner_info", "winner_list", "winners"],
        "anchor" => &["award_users"],
        _ => &[],
    };
    keys.iter().filter_map(move |key| raw[*key].as_array())
}

/// 这里只检测非空名单，让引擎转入结果处理。名单可能残缺，仍需判奖流程逐项验证。
pub fn has_winners(kind: &str, raw: &Value) -> bool {
    lists(kind, raw).any(|users| !users.is_empty())
}

// 部分名单中的有效账号足以证明开奖，但不能证明本人未中。
pub(crate) fn draw_observed(kind: &str, raw: &Value) -> bool {
    let users = lists(kind, raw);
    users.clone().map(Vec::len).sum::<usize>() <= MAX_WINNERS
        && users.flatten().any(|user| winner_uid(user).is_some())
}

// 红包实际获奖人数可少于奖池容量，不能多于容量。天选同时给出两个有效人数时必须一致。
// 只有一个名单字段为数组、人数吻合且没有后续页或残缺标记时才可能完整，随后还要检查账号有效且唯一。
fn consistent_count(kind: &str, raw: &Value, total: usize) -> bool {
    let actual = positive(&raw["award_num"]);
    let capacity = positive(&raw["total_num"]);
    let expected = match (actual, capacity) {
        (Some(a), Some(b)) if kind != "red" && a != b => None,
        (Some(a), Some(b)) if a > b => None,
        _ => actual.or(capacity),
    };
    lists(kind, raw).count() == 1 && expected == Some(total as u64)
        && matches!(raw.get("proof_complete"), None | Some(Value::Bool(true)))
        && raw.get("has_more").is_none_or(|v| *v == false || *v == 0 || *v == "0")
}

fn nickname(user: &Value) -> &str {
    let profile = if user.is_array() { &user[8] } else { &user["uinfo"] };
    [&profile["base"]["name"], &profile["uname"], &profile["name"], &user["uname"],
        &user["user_name"], &user["nickname"], &user["name"], &user[1]]
        .into_iter().filter_map(Value::as_str).map(str::trim).find(|s| !s.is_empty()).unwrap_or("")
}

/// 仅处理已绑定房间和场次的结果。部分名单也有查看价值，与本人是否命中分开判断。
pub(crate) fn log_draw(row: &Record, raw: &Value, view: &crate::model::Shared) {
    let users = lists(&row.kind, raw);
    let total = users.clone().map(Vec::len).sum::<usize>();
    if !(1..=MAX_WINNERS).contains(&total) { return; }
    let Some(limit) = view.lock().unwrap().winner_log_limit() else { return; };
    let mut seen = HashSet::with_capacity(total);
    let mut names = Vec::with_capacity(total);
    let mut complete = consistent_count(&row.kind, raw, total);
    // 重复账号仅展示一次。缺少账号但有昵称的行仍可供查看，两种情况都会把日志标为部分名单。
    for user in users.flatten() {
        let uid = winner_uid(user);
        let name = nickname(user);
        match uid {
            Some(id) if seen.insert(id) => (),
            Some(_) => { complete = false; continue; }
            None => {
                complete = false;
                if name.is_empty() { continue; }
            }
        };
        let prize = if row.kind == "red" { personal_prize(user, raw, &row.info) } else { None };
        names.push(winner_list::entry(uid, row.uid, name, prize.as_ref().map(|p|p.label.as_str())));
    }
    winner_list::write(row, view, names, complete, limit);
}

/// 对已核对身份的账本副本应用开奖证据，返回需要提交的结果变化。
/// 没有结果变化时也可能补齐红包信息，调用方仍需比较快照。日志和持久化由引擎分别处理。
pub fn apply(row: &mut Record, raw: &Value) -> Option<Change> {
    let red = row.kind == "red";
    let lists = lists(&row.kind, raw);
    let total = lists.clone().map(Vec::len).sum::<usize>();
    if total > MAX_WINNERS {
        return None;
    }
    // 身份已核对。只有类型的后续列表也可补充展示信息，不能据此判定中奖或未中。
    if red {
        row.info.fill_missing(&LotteryInfo::capture("red", "", raw));
    }
    // 只有已确认参与，或过期前已确认参与的记录，才可能据名单中的缺席判定未中。
    // 下方一旦遇到缺失或重复的账号就放弃这一结论，仍继续寻找本人中奖证据。
    let mut complete = total > 0 && consistent_count(&row.kind, raw, total)
        && (row.status == "joined"
            || (row.status == "result_unknown" && row.info.joined_before_expiry));
    let mut seen = HashSet::with_capacity(if complete { total } else { 0 });
    let mut won = false;
    let mut prize: Option<PersonalPrize> = None;
    for user in lists.flatten() {
        let Some(uid) = winner_uid(user) else {
            complete = false;
            continue;
        };
        if uid == row.uid {
            won = true;
            complete = false;
            if !red {
                if let Some(image) = crate::lottery_info::award_image_item(user)
                    .or_else(|| crate::lottery_info::award_image(raw))
                {
                    row.info.prize_image_url = Some(image);
                }
                break;
            }
            if row.info.red_title() != Some("亲密度红包") {
                if let Some(image) = personal_image(user, raw) {
                    row.info.prize_image_url = Some(image);
                }
            }
            // 同一响应可能有多个兼容名单。红包继续查找更强的本人奖品证据，证据同级时保留第一项。
            if let Some(candidate) = personal_prize(user, raw, &row.info) {
                if prize
                    .as_ref()
                    .is_none_or(|previous| candidate.quality > previous.quality)
                {
                    prize = Some(candidate);
                }
            }
        }
        if complete && !seen.insert(uid) {
            complete = false;
        }
    }
    // 类型补发可能完全不带名单，也可能只带其他人的行。只纠正先前已命中的本人原数值。
    if red && row.status == "win" && row.info.explicit_red_type {
        if let Some(count) = row.info.pending_prize_count {
            if prize.as_ref().is_none_or(|p| p.amount.is_none()) {
                prize = Some(PersonalPrize::from_packet(count, &row.info));
            }
        }
    }
    if won || prize.is_some() {
        let first = row.status != "win";
        if let Some(prize) = prize.filter(|p| {
            p.quality > row.info.prize_quality
                || (row.info.pending_prize_count.is_some() && p.pending_count.is_none() && p.amount.is_some())
                // 旧中奖记录再次收到相同奖品时，可用本次证据补齐单位，不改写相冲突的结果。
                || (p.amount.is_some() && row.info.personal_amount.is_none()
                    && row.detail == format!("本人获得 {}，请核对官方到账记录", p.label))
        }) {
            row.info.prize_quality = prize.quality;
            row.info.personal_amount = prize.amount;
            row.info.pending_prize_count = prize.pending_count;
            row.detail = format!("本人获得 {}，请核对官方到账记录", prize.label);
        } else if first {
            row.detail = "收到本人中奖证据，实际奖品请核对官方记录".into();
        } else {
            return None;
        }
        row.status = "win".into();
        return Some(if first {
            Change::Won
        } else {
            Change::PrizeUpdated
        });
    }
    if complete {
        row.status = "lose".into();
        row.detail = format!("已核对完整的 {total} 人获奖名单，未中奖");
        return Some(Change::Lost);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn red() -> Record {
        Record {
            uid: 99,
            room: 7,
            kind: "red".into(),
            id: 8,
            title: "人气红包".into(),
            status: "joined".into(),
            detail: String::new(),
            end: 100,
            updated: 1,
            info: LotteryInfo::default(),
        }
    }

    #[test]
    fn draw_details_respect_limits_and_ignore_replays_and_private_fields() {
        use crate::model::{Config, Shared};
        let view = Shared::default();
        let row = red();
        let mut cfg = Config { log_detail_limit: 256, log_winners: false, ..Default::default() };
        let users: Vec<_> = (1..=100).map(|uid| json!([uid, "匿名", 0, 0, false, 600, null, null,
            {"uid":uid,"base":{"name":format!("观众{uid}")},"extra":"未授权字段"}])).collect();
        let raw = json!({"winner_info":users,"award_num":100});
        view.lock().unwrap().configure_logs(cfg.clone().into());
        log_draw(&row, &raw, &view);
        assert!(view.lock().unwrap().logs.is_empty());
        cfg.log_winners = true;
        view.lock().unwrap().configure_logs(cfg.into());
        log_draw(&row, &raw, &view);
        log_draw(&row, &raw, &view);
        let locked = view.lock().unwrap();
        let logs = &locked.logs;
        assert!(logs.len() > 1);
        let mut lines = Vec::new();
        for entry in logs.iter() {
            let (_, body) = entry.split_once("] ").unwrap();
            assert!(body.chars().count() <= 256);
            assert!(body.contains("完整名单 100 人") && body.contains("段"));
            assert!(!body.contains("未授权字段") && !body.contains('…'));
            lines.extend(body.lines().skip(1));
        }
        assert_eq!(lines.len(), 100);
        assert_eq!(lines[98], "UID 99（本人） · 观众99 · 6 电池");
        assert_eq!(lines[99], "UID 100 · 观众100 · 6 电池");
    }

    #[test]
    fn incomplete_and_invalid_draws_do_not_prove_loss_or_leak_unrelated_data() {
        let view = crate::model::Shared::default();
        let mut row = red();
        for raw in [json!({"winners":[]}), json!({"winners":[null,{}]}),
            json!({"winners":vec![json!([9]);5001]})] {
            log_draw(&row, &raw, &view);
        }
        assert!(view.lock().unwrap().logs.is_empty());
        let raw = json!({"winner_list":[{"uid":2,"uname":"https://example.org"}, {"uid":2},
            {"user_id":"3","user_name":"小三"}],"award_num":3});
        log_draw(&row, &raw, &view);
        let v = view.lock().unwrap();
        assert_eq!(v.logs.len(), 1);
        assert!(v.logs[0].contains("部分名单 2 人") && v.logs[0].contains("小三"));
        assert!(!v.logs[0].contains("example.org"));
        assert_eq!(apply(&mut row, &raw), None);
        assert_eq!(row.status, "joined");
    }

    #[test]
    fn tuple_profile_uid_has_priority() {
        assert_eq!(
            winner_uid(&json!([99,0,0,0,0,0,0,0,{"uid":123}])),
            Some(123)
        );
        assert_eq!(winner_uid(&json!([99])), Some(99));
        assert_eq!(
            winner_uid(&json!({"uinfo":{"uid":123},"uid":99})),
            Some(123)
        );
        assert_eq!(winner_uid(&json!({"user_id":"123"})), Some(123));
    }

    #[test]
    fn actual_winners_take_priority_over_pool_capacity() {
        let users: Vec<_> = (1..=33).map(|uid| json!({"uid":uid})).collect();
        for key in ["winner_info", "winner_list", "winners"] {
            let mut row = red();
            let mut raw = json!({"award_num":"33", "total_num":100});
            raw[key] = json!(users);
            assert_eq!(apply(&mut row, &raw), Some(Change::Lost));
            assert_eq!(row.status, "lose");
            assert!(!row.awaiting_result());
            assert_eq!(apply(&mut row, &raw), None);
            raw["award_num"] = json!(0);
            assert_eq!(apply(&mut red(), &raw), None);
            raw["total_num"] = json!(33);
            assert_eq!(apply(&mut red(), &raw), Some(Change::Lost));
        }
    }

    #[test]
    fn anchor_win_keeps_only_a_verified_prize_image_source() {
        let mut row = Record {
            uid: 99, room: 7, kind: "anchor".into(), id: 8,
            title: "限定周边".into(), status: "joined".into(), detail: String::new(),
            end: 100, updated: 1, info: LotteryInfo::default(),
        };
        let raw = json!({"award_num":1,"total_num":1,"award_users":[{
            "uid":99,"award_pic":"https://s1.hdslb.com/bfs/live/prize.png"
        }]});
        assert_eq!(apply(&mut row, &raw), Some(Change::Won));
        assert_eq!(row.info.prize_image_url.as_deref(), Some("https://s1.hdslb.com/bfs/live/prize.png"));

        let mut untrusted = Record { status: "joined".into(), ..row };
        untrusted.info.prize_image_url = None;
        let raw = json!({"award_num":1,"total_num":1,"award_users":[{
            "uid":99,"award_pic":"https://not-bilibili.example/prize.png"
        }]});
        assert_eq!(apply(&mut untrusted, &raw), Some(Change::Won));
        assert_eq!(untrusted.info.prize_image_url, None);
    }

    #[test]
    fn red_win_uses_own_prize_image_instead_of_generic_icon() {
        let expected = "https://s1.hdslb.com/bfs/live/own-prize.png";
        for user in [
            json!({"uid":99,"gift_pic":"//s1.hdslb.com/bfs/live/own-prize.png"}),
            json!({"uid":99,"award":{"gift_pic":expected}}),
            json!({"uid":99,"gift_id":12}),
            json!([99,"",0,12]),
        ] {
            let raw = json!({
                "icon_url":"https://i0.hdslb.com/bfs/live/red-icon.png",
                "winner_info":[{"uid":98,"gift_pic":"https://i0.hdslb.com/bfs/live/other-user.png"},user],
                "awards":{
                    "1":{"gift_pic":"https://i0.hdslb.com/bfs/live/other-prize.png"},
                    "12":{"gift_name":"本人奖品","gift_pic":expected}
                }
            });
            let mut row = red();
            assert_eq!(apply(&mut row, &raw), Some(Change::Won));
            assert_eq!(row.info.prize_image_url.as_deref(), Some(expected));
            assert_eq!(row.status, "win");
        }
    }

    #[test]
    fn red_win_rejects_untrusted_or_unrelated_images_and_preserves_text_fallback() {
        for icon in [json!("https://i0.hdslb.com/bfs/live/red-icon.png"), Value::Null] {
            let raw = json!({
                "icon_url":icon,
                "gift_pic":"https://i0.hdslb.com/bfs/live/unrelated-top-level.png",
                "winner_info":[{"uid":99,"gift_id":12,"gift_pic":"https://evil.example/prize.png",
                    "award":{"gift_pic":"https://evil.example/nested.png"}}],
                "awards":{
                    "1":{"gift_pic":"https://i0.hdslb.com/bfs/live/not-ours.png"},
                    "12":{"gift_name":"本人奖品","gift_pic":"https://evil.example/pool.png"}
                }
            });
            let mut row = red();
            assert_eq!(apply(&mut row, &raw), Some(Change::Won));
            assert_eq!(row.info.prize_image_url.as_deref(), icon.as_str());
            assert!(row.detail.contains("本人奖品"), "图片无效仍应保留文字中奖信息");
        }
        let mut intimacy = red();
        let raw = json!({"rp_type":4,"icon_url":"https://i0.hdslb.com/bfs/live/red-icon.png",
            "winner_info":[{"uid":99,"gift_pic":"https://i0.hdslb.com/bfs/live/prize.png"}]});
        assert_eq!(apply(&mut intimacy, &raw), Some(Change::Won));
        assert_eq!(intimacy.info.prize_image_url, None);
    }

    #[test]
    fn partial_ambiguous_and_malformed_lists_cannot_prove_a_loss() {
        for raw in [
            json!({"lot_status":2,"award_num":1}),
            json!({"award_num":0,"winner_info":[]}),
            json!({"winner_info":[[2]]}),
            json!({"award_num":2,"winner_info":[[2]]}),
            json!({"award_num":1,"winner_info":[[2],[3]]}),
            json!({"award_num":2,"winner_info":[[2],{"user_id":"2"}]}),
            json!({"award_num":2,"winner_info":[[2],{}]}),
            json!({"award_num":1,"winner_info":[{"uid":0}]}),
            json!({"award_num":1,"winner_info":[{"uid":true}]}),
            json!({"award_num":1,"winner_info":[{"uid":"9007199254740992"}]}),
            json!({"award_num":1,"winner_info":[[2]],"proof_complete":false}),
            json!({"award_num":1,"winner_info":[[2]],"has_more":true}),
            json!({"award_num":1,"winner_info":[[2]],"winners":[[3]]}),
            json!({"winner_info":vec![json!([99]);5001]}),
        ] {
            let mut row = red();
            assert_eq!(apply(&mut row, &raw), None);
            let mut expected = red();
            expected.info.prize_image_url = row.info.prize_image_url.clone();
            assert_eq!(row, expected);
        }
        let mut row = red();
        let users: Vec<_> = (100..5100).map(|id| json!([id])).collect();
        assert_eq!(
            apply(&mut row, &json!({"winner_info":users,"award_num":5000})),
            Some(Change::Lost)
        );
    }

    // 过期前已确认参与的标记须能跨重启保留。后到的本人中奖证据可纠正未中，反向重放不能抹去中奖。
    #[test]
    fn negative_evidence_requires_actual_participation_even_after_restart() {
        let raw = json!({"total_num":1,"winners":[[2]]});
        for status in [
            "uncertain",
            "found",
            "skipped",
            "ended",
            "result_unknown",
            "win",
            "lose",
        ] {
            let mut row = Record {
                status: status.into(),
                ..red()
            };
            assert_eq!(apply(&mut row, &raw), None);
            assert_eq!(row.status, status);
        }
        let mut expired = Record {
            status: "result_unknown".into(),
            ..red()
        };
        expired.info.joined_before_expiry = true;
        let mut restored: Record = serde_json::from_value(json!(expired)).unwrap();
        assert_eq!(apply(&mut restored, &raw), Some(Change::Lost));
        assert_eq!(
            apply(
                &mut restored,
                &json!({"winners":[[99]],"proof_complete":false})
            ),
            Some(Change::Won)
        );
        assert_eq!(apply(&mut restored, &raw), None);
        assert_eq!(restored.status, "win");
    }

    #[test]
    fn anchor_result_requires_consistent_count_and_keeps_its_own_title() {
        let mut row = Record {
            kind: "anchor".into(),
            title: "抱枕".into(),
            ..red()
        };
        let check = json!({"award_num":2,"award_users":[{"uid":2},{"uid":3}]});
        assert_eq!(apply(&mut row.clone(), &check), Some(Change::Lost));
        let conflict = json!({"award_num":2,"total_num":1,"award_users":[{"uid":2}]});
        assert_eq!(apply(&mut row, &conflict), None);
        assert_eq!(
            apply(&mut row, &json!({"award_users":[{"uid":2}],"total_num":2})),
            None
        );
        assert_eq!(
            apply(&mut row, &json!({"award_users":[{"uid":2}],"total_num":1})),
            Some(Change::Lost)
        );
        assert_eq!(
            apply(
                &mut row,
                &json!({"award_users":[{"uid":99,"gift_name":"电池","gift_num":600}]})
            ),
            Some(Change::Won)
        );
        assert_eq!(row.title, "抱枕");
        assert!(!row.detail.contains("电池"));
    }

    #[test]
    fn personal_units_and_aliases_do_not_use_pool_prices_or_other_winners() {
        for (user, expected) in [
            (
                json!({"uid":99,"award_name":"电池","gift_num":600}),
                "6 电池",
            ),
            (
                json!({"user_id":"99","award":{"giftName":"电池红包","count":"150"}}),
                "1.5 电池",
            ),
            (json!({"uid":99,"awardName":"电池","num":1}), "0.01 电池"),
            (
                json!({"uid":99,"gift_name":"亲密度","gift_num":1}),
                "1亲密度",
            ),
            (
                json!({"uid":99,"gift_name":"棒棒糖","gift_num":"600"}),
                "棒棒糖 ×600",
            ),
            (json!([99, "", 0, 34758, false, 700]), "棒棒糖"),
            (json!([99, "", 0, "0", false, 150001]), "1500.01 电池"),
        ] {
            let mut row = red();
            let raw = json!({"winner_info":[{"uid":98,"award_name":"电池","gift_num":99000},user],
                "award_num":33,"total_price":90000,"awards":{"34758":{"award_name":"棒棒糖","num":93,"award_price":100}}});
            assert_eq!(apply(&mut row, &raw), Some(Change::Won));
            assert_eq!(
                row.detail,
                format!("本人获得 {expected}，请核对官方到账记录")
            );
            assert_eq!(apply(&mut row, &raw), None);
            assert!(!serde_json::to_string(&row).unwrap().contains("winner_info"));
        }
        for num in [
            json!(false),
            json!(null),
            json!(1.5),
            json!(-1),
            json!("bad"),
        ] {
            let mut row = red();
            assert_eq!(
                apply(
                    &mut row,
                    &json!({"winners":[{"uid":99,"award_name":"电池","num":num,"award_price":600}],"total_price":90000})
                ),
                Some(Change::Won)
            );
            assert_eq!(row.detail, "本人获得 电池，请核对官方到账记录");
        }
    }

    #[test]
    fn legacy_pool_and_explicit_type_agree_with_personal_units() {
        let mut row = red();
        row.info.awards = "亲密度×12".into();
        let tuple = json!({"winner_info":[[99,"",0,0,false,12]]});
        assert_eq!(apply(&mut row, &tuple), Some(Change::Won));
        assert!(row.detail.contains("12亲密度"));

        let mut row = red();
        row.info.intimacy = true;
        let raw = json!({"rp_type":3,"intimacy_desc":"附赠亲密度","award_name":"亲密度"});
        assert_eq!(apply(&mut row, &raw), None);
        assert_eq!(row.status, "joined");
        let mut restored: Record = serde_json::from_value(json!(row)).unwrap();
        let mut replay = tuple;
        replay["intimacy_desc"] = json!("附赠亲密度");
        assert_eq!(apply(&mut restored, &replay), Some(Change::Won));
        assert_eq!(restored.display_title(), "电池红包");
        assert!(restored.detail.contains("0.12 电池"));
    }

    #[test]
    fn result_supplies_missing_packet_type() {
        for (rp_type, expected) in [(3, "电池红包"), (4, "亲密度红包"), (0, "人气红包")] {
            let mut row = red();
            let raw = json!({"rp_type":rp_type,"winner_info":[{"uid":99}]});
            assert_eq!(apply(&mut row, &raw), Some(Change::Won));
            let restored: Record = serde_json::from_value(json!(row)).unwrap();
            assert_eq!(restored.display_title(), expected);
        }
    }

    #[test]
    fn packet_type_and_personal_count_can_arrive_in_either_order_across_restarts() {
        let draw = json!({"winner_info":[[99,"",0,0,false,12]]});
        for (rp_type, title, label, amount) in [
            (4, "亲密度红包", "12亲密度", PersonalAmount::Intimacy(12)),
            (3, "电池红包", "0.12 电池", PersonalAmount::Battery(12)),
        ] {
            let packet = json!({"rp_type":rp_type});
            let mut row = red();
            assert_eq!(apply(&mut row, &draw), Some(Change::Won));
            assert_eq!(row.info.pending_prize_count, Some(12));
            assert_eq!(row.info.personal_amount, None);
            assert_eq!(apply(&mut row, &json!({"rp_type":0})), None);
            let mut restored: Record = serde_json::from_value(json!(row)).unwrap();
            assert_eq!(apply(&mut restored, &packet), Some(Change::PrizeUpdated));
            assert_eq!(restored.status, "win");
            assert_eq!(restored.display_title(), title);
            assert_eq!(restored.detail, format!("本人获得 {label}，请核对官方到账记录"));
            assert_eq!(restored.info.prize_quality, PrizeQuality::Amount);
            assert_eq!(restored.info.personal_amount, Some(amount));
            assert_eq!(restored.info.pending_prize_count, None);
            assert_eq!(apply(&mut restored, &packet), None);
            assert_eq!(apply(&mut restored, &draw), None);

            let mut early = red();
            assert_eq!(apply(&mut early, &packet), None);
            let mut early: Record = serde_json::from_value(json!(early)).unwrap();
            assert_eq!(apply(&mut early, &draw), Some(Change::Won));
            assert_eq!(early, restored);
        }
    }

    #[test]
    fn late_type_uses_only_unlabelled_personal_counts_and_preserves_explicit_prizes() {
        let mut row = red();
        let draw = json!({"intimacy_desc":"亲密度", "winners":[[99,"",0,0,false,12]]});
        assert_eq!(apply(&mut row, &draw), Some(Change::Won));
        assert!(row.detail.contains("12亲密度"));
        let other = json!({"rp_type":3,"award_num":1,"winners":[[8,"",0,0,false,800]]});
        assert_eq!(apply(&mut row, &other), Some(Change::PrizeUpdated));
        assert_eq!(row.info.personal_amount, Some(PersonalAmount::Battery(12)));
        assert!(row.detail.contains("0.12 电池"));

        for user in [
            json!({"uid":99,"award_name":"电池","num":200}),
            json!({"uid":99,"gift_name":"棒棒糖","num":3}),
        ] {
            let mut row = red();
            assert_eq!(apply(&mut row, &json!({"winners":[user]})), Some(Change::Won));
            let previous = row.clone();
            assert_eq!(apply(&mut row, &json!({"rp_type":4})), None);
            assert_eq!(row.detail, previous.detail);
            assert_eq!(row.info.personal_amount, previous.info.personal_amount);
        }
    }

    #[test]
    fn sparse_replays_keep_personal_amount_and_richer_evidence_can_correct_it() {
        let tuple = json!({"winner_info":[[99,"",0,0,false,12]]});
        let mut row = red();
        assert_eq!(apply(&mut row, &tuple), Some(Change::Won));
        assert!(row.detail.contains("0.12 电池"));
        let mut named = tuple.clone();
        named["rp_type"] = json!(4);
        assert_eq!(apply(&mut row, &named), Some(Change::PrizeUpdated));
        let mut restored: Record = serde_json::from_value(json!(row)).unwrap();
        for raw in [&tuple, &named, &json!({"winner_info":[{"uid":99}]})] {
            assert_eq!(apply(&mut restored, raw), None);
            assert!(restored.detail.contains("12亲密度"));
        }
        let info = LotteryInfo::capture("red", "", &json!({"rp_type":4}));
        let mut known = Record { info, ..red() };
        assert_eq!(apply(&mut known, &tuple), Some(Change::Won));
        assert!(known.detail.contains("12亲密度"));
        let mut explicit = tuple;
        explicit["awards"] = json!({"0":{"award_name":"电池红包"}});
        let mut row = Record {
            info: known.info,
            ..red()
        };
        row.info.prize_quality = PrizeQuality::Unknown;
        assert_eq!(apply(&mut row, &explicit), Some(Change::Won));
        assert!(row.detail.contains("0.12 电池"));
    }
}
