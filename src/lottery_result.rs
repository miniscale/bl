//! 共用 HTTP、弹幕及已结束列表的开奖判定。只提取本人的奖项，不保存整份名单。
use crate::api::text;
use crate::ledger::Record;
use crate::lottery_info::{battery_value, bounded, PrizeQuality};
use serde_json::Value;
use std::collections::HashSet;

const MAX_WINNERS: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Won,
    PrizeUpdated,
    Lost,
}

// 只接受可精确表示的十进制整数，拒绝布尔、浮点、负数和超大值。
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

fn winner_uid(user: &Value) -> Option<u64> {
    if user.is_array() {
        // 数组优先使用嵌套资料，缺失资料时回退到第一列 UID。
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

fn personal_prize(user: &Value, raw: &Value, intimacy: bool) -> Option<(PrizeQuality, String)> {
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

    // 数组第六列仅在 gift_id 为 0 时代表个人金额或亲密度。普通礼物只取名称。
    if tuple && gift_id == Some(0) {
        let amount = positive(&user[5]);
        if matches!(name, "亲密度" | "亲密度红包") || (name.is_empty() && intimacy) {
            return Some(match amount {
                Some(n) => (PrizeQuality::Amount, format!("{n}亲密度")),
                None => (PrizeQuality::Name, "亲密度".into()),
            });
        }
        if let Some(n) = amount {
            match name {
                "" => return Some((PrizeQuality::InferredBattery, battery_value(n))),
                "电池" | "电池红包" => return Some((PrizeQuality::Amount, battery_value(n))),
                _ => {}
            }
        }
    }
    let name = bounded(name, 80);
    if name.is_empty() {
        return None;
    }
    let count = [user, award]
        .into_iter()
        .flat_map(|part| ["gift_num", "num", "count"].map(|key| &part[key]))
        .find(|value| !value.is_null())
        .and_then(positive);
    let Some(count) = count else {
        return Some((PrizeQuality::Name, name));
    };
    let prize = match name.as_str() {
        "电池" | "电池红包" => battery_value(count),
        "亲密度" | "亲密度红包" => format!("{count}亲密度"),
        _ if count > 1 => format!("{name} ×{count}"),
        _ => name,
    };
    Some((PrizeQuality::Amount, prize))
}

fn lists<'a>(kind: &str, raw: &'a Value) -> impl Iterator<Item = &'a Vec<Value>> + Clone {
    let keys: &'static [&str] = match kind {
        "red" => &["winner_info", "winner_list", "winners"],
        "anchor" => &["award_users"],
        _ => &[],
    };
    keys.iter().filter_map(move |key| raw[*key].as_array())
}

pub fn has_winners(kind: &str, raw: &Value) -> bool {
    lists(kind, raw).any(|users| !users.is_empty())
}

/// 返回状态变化，调用方先持久化，只在第一次中奖时通知。上游已核对房间及抽奖 ID。
pub fn apply(row: &mut Record, raw: &Value) -> Option<Change> {
    let red = row.kind == "red";
    let lists = lists(&row.kind, raw);
    let total = lists.clone().map(Vec::len).sum::<usize>();
    if total > MAX_WINNERS {
        return None;
    }
    // 身份已核对。只有类型的后续列表也可补充展示信息，不能据此判定中奖或未中。
    if red {
        row.info.fill_missing(&crate::lottery_info::LotteryInfo::capture("red", "", raw));
    }
    if total == 0 {
        return None;
    }
    // 红包的奖池名额可能未发完。天选 Check 有时仅提供 award_num，两个口径不一致则保留待确认。
    let actual = positive(&raw["award_num"]);
    let capacity = positive(&raw["total_num"]);
    let expected = match (actual, capacity) {
        (Some(a), Some(b)) if !red && a != b => None,
        (Some(a), Some(b)) if a > b => None,
        _ => actual.or(capacity),
    };
    // 多个别名同时出现可能互相矛盾。允许采信明确中奖，禁止据此推断未中。
    let mut complete = lists.clone().count() == 1
        && expected == Some(total as u64)
        && matches!(raw.get("proof_complete"), None | Some(Value::Bool(true)))
        && raw
            .get("has_more")
            .is_none_or(|v| *v == false || *v == 0 || *v == "0")
        && (row.status == "joined"
            || (row.status == "result_unknown" && row.info.joined_before_expiry));
    let mut seen = HashSet::with_capacity(if complete { total } else { 0 });
    let mut won = false;
    let mut prize = None;
    let intimacy = red && row.info.red_title() == Some("亲密度红包");
    for user in lists.flatten() {
        let Some(uid) = winner_uid(user) else {
            complete = false;
            continue;
        };
        if uid == row.uid {
            won = true;
            complete = false;
            if !red {
                break;
            }
            if let Some(candidate) = personal_prize(user, raw, intimacy) {
                if prize
                    .as_ref()
                    .is_none_or(|(quality, _)| candidate.0 > *quality)
                {
                    prize = Some(candidate);
                }
            }
        }
        if complete && !seen.insert(uid) {
            complete = false;
        }
    }
    if won {
        let first = row.status != "win";
        if let Some((quality, name)) =
            prize.filter(|(quality, _)| *quality > row.info.prize_quality)
        {
            row.info.prize_quality = quality;
            row.detail = format!("本人获得 {name}，请核对官方到账记录");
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
    use crate::lottery_info::LotteryInfo;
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
            assert_eq!(row, red());
        }
        let mut row = red();
        let users: Vec<_> = (100..5100).map(|id| json!([id])).collect();
        assert_eq!(
            apply(&mut row, &json!({"winner_info":users,"award_num":5000})),
            Some(Change::Lost)
        );
    }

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
