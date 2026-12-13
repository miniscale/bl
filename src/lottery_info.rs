//! 保存有界展示文案和开奖所需的最少上下文，不保存原始名单或其他获奖者的资料。
//! 参与资格、费用和防重始终由原始响应及账本状态判定。
use crate::api::{num, text};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrizeQuality {
    #[default]
    Unknown,
    Name,
    InferredBattery,
    Amount,
}

impl PrizeQuality {
    pub fn is_unknown(&self) -> bool {
        *self == Self::Unknown
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LotteryInfo {
    pub host: String,
    pub sender: String,
    pub awards: String,
    /// 红包整个奖池的价值，单位为百分之一电池，非参与费用或本人所得。
    pub total_price: Option<u64>,
    pub requirement: String,
    /// 零礼物 ID 的数组既可能表示亲密度，也可能表示电池。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub intimacy: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub battery: bool,
    /// 仅 rp_type 为 3/4 时置位，防止后续稀疏响应的名称或描述覆盖明确类型。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub explicit_red_type: bool,
    /// 过期后 joined 和 uncertain 均显示为结果未知，只有前者能据完整名单确认未中。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub joined_before_expiry: bool,
    /// 个人奖品文案在 Record.detail 中，记录证据强度以防稀疏重放覆盖已知数量。
    #[serde(skip_serializing_if = "PrizeQuality::is_unknown")]
    pub prize_quality: PrizeQuality,
}

pub(crate) fn bounded(value: &str, limit: usize) -> String {
    let mut chars = value.trim().chars().filter(|c| !c.is_control());
    let mut s: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        s.push('…');
    }
    s
}

pub(crate) fn battery_value(price: u64) -> String {
    let (whole, fraction) = (price / 100, price % 100);
    match fraction {
        0 => format!("{whole} 电池"),
        n if n % 10 == 0 => format!("{whole}.{} 电池", n / 10),
        n => format!("{whole}.{n:02} 电池"),
    }
}

fn first<'a>(values: &[&'a Value]) -> &'a str {
    values
        .iter()
        .map(|v| text(v).trim())
        .find(|v| !v.is_empty())
        .unwrap_or("")
}

fn red_gifts(v: &Value) -> Option<&Vec<Value>> {
    ["awards", "award_list", "awardList"]
        .into_iter()
        .filter_map(|key| v[key].as_array())
        .find(|a| !a.is_empty())
}

/// 仅用于本次业务判断，不把未裁剪文案写入历史。
pub(crate) fn filter_awards(v: &Value) -> String {
    let names = red_gifts(v).into_iter().flatten()
        .map(|gift| first(&[&gift["gift_name"], &gift["giftName"]]))
        .filter(|name| !name.is_empty()).collect::<Vec<_>>();
    if names.is_empty() { text(&v["intimacy_desc"]).trim().into() } else { names.join("、") }
}

fn red_awards(v: &Value) -> String {
    let awards = red_gifts(v);
    let mut items = Vec::new();
    if let Some(awards) = awards {
        for gift in awards.iter().take(12) {
            let name = bounded(first(&[&gift["gift_name"], &gift["giftName"]]), 36);
            if name.is_empty() {
                continue;
            }
            let count = num(&gift["num"]);
            items.push(if count > 0 {
                format!("{name}×{count}")
            } else {
                name
            });
        }
        if !items.is_empty() && awards.len() > 12 {
            items.push("…".into());
        }
    }
    if items.is_empty() {
        bounded(text(&v["intimacy_desc"]), 160)
    } else {
        bounded(&items.join("、"), 160)
    }
}

fn requirement(kind: &str, v: &Value) -> String {
    let hint = first(&[
        &v["require_text"],
        &v["requireText"],
        &v["join_requirement_text"],
    ]);
    if kind == "red" && v["join_requirement"] == 2 && v["receive_type"] != 1 {
        let label = match v["_fans"] {
            Value::Bool(true) => "粉丝团资格已满足（接口确认）",
            Value::Bool(false) => "粉丝团资格未满足（接口确认）",
            Value::Null if v.get("_fans").is_some() => "粉丝团资格未确认",
            _ => "需要粉丝团资格",
        };
        return if hint.is_empty() || hint == label {
            label.into()
        } else {
            bounded(&format!("{label} · {hint}"), 96)
        };
    }
    if !hint.is_empty() {
        return bounded(hint, 96);
    }
    let label = if kind == "red" {
        match v["join_requirement"].as_u64() {
            _ if v["receive_type"] == 1 => "需在官方页面分享",
            Some(1) => "需要关注",
            _ => "",
        }
    } else {
        match v["require_type"].as_u64() {
            Some(1) => "需要关注主播",
            Some(2) => "需要粉丝勋章",
            Some(3) => "需要大航海身份",
            Some(4) => "需要加入粉丝团",
            Some(5) => "有主站等级要求",
            _ => "",
        }
    };
    label.into()
}

impl LotteryInfo {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub fn capture(kind: &str, host: &str, v: &Value) -> Self {
        let mut info = Self {
            host: bounded(host, 40),
            requirement: requirement(kind, v),
            ..Self::default()
        };
        if kind == "red" {
            info.sender = bounded(
                first(&[
                    &v["sender_name"],
                    &v["sender_uinfo"]["base"]["name"],
                    &v["sender_info"]["uname"],
                    &v["sender_uinfo"]["uname"],
                    &v["uname"],
                ]),
                40,
            );
            info.awards = red_awards(v);
            let rp_type = num(&v["rp_type"]);
            info.explicit_red_type = matches!(rp_type, 3 | 4);
            if info.explicit_red_type {
                info.intimacy = rp_type == 4;
                info.battery = rp_type == 3;
            } else {
                let name = text(&v["award_name"]).trim();
                info.intimacy = !text(&v["intimacy_desc"]).trim().is_empty()
                    || matches!(name, "亲密度" | "亲密度红包");
                info.battery = matches!(name, "电池" | "电池红包");
            }
            let price = &v["total_price"];
            info.total_price = price
                .as_u64()
                .or_else(|| price.as_str()?.trim().parse().ok());
        } else if kind == "anchor" && num(&v["award_num"]) > 0 {
            info.awards = format!("{} 份", num(&v["award_num"]));
        }
        info
    }

    /// 旧账本可能只有奖池文案。混合奖池、截断或不完整的数量均不推断类型。
    pub fn red_title(&self) -> Option<&'static str> {
        let pool_is = |names: [&str; 2]| {
            self.awards.split('、').all(|part| {
                let (name, count) = part.split_once('×').unwrap_or((part, "1"));
                names.contains(&name.trim()) && count.parse::<u64>().is_ok()
            })
        };
        if self.intimacy || (!self.battery && pool_is(["亲密度", "亲密度红包"])) {
            Some("亲密度红包")
        } else if self.battery || pool_is(["电池", "电池红包"]) {
            Some("电池红包")
        } else {
            None
        }
    }

    /// 同一抽奖的列表、详情和后续推送可能各缺一部分字段，明确的零价也要保留。
    pub fn fill_missing(&mut self, other: &Self) {
        if !self.explicit_red_type {
            if other.explicit_red_type {
                self.explicit_red_type = true;
                self.intimacy = other.intimacy;
                self.battery = other.battery;
            } else {
                self.intimacy |= other.intimacy;
                self.battery |= other.battery;
            }
        }
        if self.host.is_empty() {
            self.host.clone_from(&other.host);
        }
        if self.sender.is_empty() {
            self.sender.clone_from(&other.sender);
        }
        if self.awards.is_empty() {
            self.awards.clone_from(&other.awards);
        }
        if self.total_price.is_none() {
            self.total_price = other.total_price;
        }
        if self.requirement.is_empty() {
            self.requirement.clone_from(&other.requirement);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prize_quality_preserves_legacy_encoding_and_order() {
        use PrizeQuality::*;
        let empty: LotteryInfo = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.prize_quality, Unknown);
        assert!(serde_json::to_value(empty).unwrap().get("prize_quality").is_none());
        assert!(Unknown < Name && Name < InferredBattery && InferredBattery < Amount);
        for (quality, encoded) in [(Name,"name"),(InferredBattery,"inferred_battery"),(Amount,"amount")] {
            let info: LotteryInfo = serde_json::from_value(json!({"prize_quality":encoded})).unwrap();
            assert_eq!(info.prize_quality, quality);
            assert_eq!(serde_json::to_value(info).unwrap()["prize_quality"],encoded);
        }
    }

    #[test]
    fn sparse_responses_keep_known_prizes_and_respect_explicit_zero() {
        let list = LotteryInfo::capture(
            "red",
            "示例主播",
            &json!({
                "sender_info":{"uname":"示例发包人"},"award_list":[{"gift_name":"星星","num":"2"}],
                "total_price":"2020", "requireText":"需要关注"
            }),
        );
        assert_eq!(list.total_price, Some(2020));
        let mut details = LotteryInfo::capture(
            "red",
            "",
            &json!({
                "total_price":0, "join_requirement":2, "_fans":true
            }),
        );
        details.fill_missing(&list);
        assert_eq!(details.total_price, Some(0));
        assert_eq!(details.awards, "星星×2");
        assert_eq!(details.host, "示例主播");
        assert_eq!(details.sender, "示例发包人");
        assert_eq!(details.requirement, "粉丝团资格已满足（接口确认）");
        let mut missing = LotteryInfo::capture("red", "", &json!({"total_price": -1}));
        assert!(missing.is_empty());
        missing.fill_missing(&details);
        assert_eq!(missing, details);
    }

    #[test]
    fn snapshot_keeps_only_bounded_display_fields() {
        let huge = "🌟".repeat(500);
        let info = LotteryInfo::capture(
            "red",
            &huge,
            &json!({
                "sender_name": huge, "intimacy_desc": huge, "require_text": huge, "sender_uid":123456
            }),
        );
        assert_eq!(info.host.chars().count(), 41);
        assert_eq!(info.awards.chars().count(), 161);
        assert_eq!(info.requirement.chars().count(), 97);
        assert!(!serde_json::to_string(&info).unwrap().contains("123456"));
        let anchor = LotteryInfo::capture(
            "anchor",
            "晴天",
            &json!({"award_num": 3, "require_type": 1}),
        );
        assert_eq!(anchor.awards, "3 份");
        assert_eq!(anchor.requirement, "需要关注主播");
        assert!(anchor.sender.is_empty() && anchor.total_price.is_none());
    }
}
