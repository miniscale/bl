//! 为账本提取限长的展示文案、红包类型和本人的判奖依据。原始名单与其他获奖者资料不写入此快照。
//! 参与时另取本轮奖品名做关键词筛选，资格和费用仍须核对接口数据，不能从展示文案还原。
use crate::api::{num, text};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const INTIMACY_TITLE: &str = "亲密度红包";
const BATTERY_TITLE: &str = "电池红包";
const CAPTAIN_TITLE: &str = "舰长红包";

fn captain_gift(name: &str) -> bool {
    if matches!(name, "舰长" | CAPTAIN_TITLE | "上舰") {
        return true;
    }
    // 只识别完整的折扣奖名，避免把“上舰提醒”等普通礼物当作舰长红包。
    let Some(discount) = name.strip_suffix("折上舰") else { return false };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match discount.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(discount),
    }
}

/// 声明顺序就是判奖时比较的证据强度。同一人多次出现时优先保留强证据，旧账本缺省为未知。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrizeQuality {
    #[default]
    Unknown,
    Name,
    // 只知道数值，暂按电池格式显示。后续明确单位可纠正，汇总时不计入已知电池所得。
    InferredBattery,
    Amount,
}

impl PrizeQuality {
    pub fn is_unknown(&self) -> bool {
        *self == Self::Unknown
    }
}

/// 仅来自本人获奖项。电池按百分之一计，亲密度和普通礼物各按原数量计。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonalAmount {
    Battery(u64),
    Intimacy(u64),
    Gift(u64),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LotteryInfo {
    pub host: String,
    pub sender: String,
    pub awards: String,
    /// 中奖通知使用的奖品图；只保存经官方 CDN 校验的来源地址，图片本体由通知缓存管理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prize_image_url: Option<String>,
    /// 红包整个奖池的价值，单位为百分之一电池，非参与费用或本人所得。
    pub total_price: Option<u64>,
    pub requirement: String,
    /// 接口给出的参与方式，如预约当前挂载的游戏；与 require_type 表示的资格条件分开保存。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub method: String,
    /// 接口明确给出 join_type=0 且无额外提示。直接参与没有额外方式，也不能从旧快照继承预约提示。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub direct_join: bool,
    /// 获奖数组中礼物编号为零时可能表示亲密度或电池，需要结合红包类型解释数值。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub intimacy: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub battery: bool,
    /// 接口用 `rp_type` 明确指定电池或亲密度时置位，合并时优先于名称和描述推断的类型。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub explicit_red_type: bool,
    /// 过期后 joined 和 uncertain 均显示为结果未知，只有前者能据完整名单确认未中。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub joined_before_expiry: bool,
    /// 个人奖品文案在 Record.detail 中，记录证据强度以防稀疏重放覆盖已知数量。
    #[serde(skip_serializing_if = "PrizeQuality::is_unknown")]
    pub prize_quality: PrizeQuality,
    /// 旧账本缺失此字段，只有名称或推断单位时也不写入明确数量。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal_amount: Option<PersonalAmount>,
    /// 本人零号礼物行缺少奖名且红包类型未确认时保留原数值，供后到的 rp_type 纠正单位。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_prize_count: Option<u64>,
    /// 接口给出的红包开始时间（Unix 秒），不以本地发现时间代替。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub red_start_at: Option<u64>,
}

pub(crate) fn api_start_time(v: &Value) -> Option<u64> {
    ["start_time", "startTime"]
        .into_iter()
        .map(|key| num(&v[key]))
        .find(|&seconds| seconds > 0)
}

// 去掉首尾空白和控制字符后按字符数截取，省略号另占一个字符。日志分段还需为它留出空间。
pub(crate) fn bounded(value: &str, limit: usize) -> String {
    let mut chars = value.trim().chars().filter(|c| !c.is_control());
    let mut s: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        s.push('…');
    }
    s
}

// 奖池总价与本人电池数共用百分之一电池的整数单位。直接拆出小数部分，避免浮点舍入影响旧文案核对。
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

/// 参与核对只使用当前接口的完整奖池，不从历史标题或截断过的展示文案反推。
pub(crate) fn captain_pool(v: &Value) -> Option<&[Value]> {
    let gifts = red_gifts(v)?;
    let consistent = ["awards", "award_list", "awardList"].iter().all(|key| {
        let raw = &v[*key];
        raw.is_null() || raw.as_array().is_some_and(|pool| pool.is_empty() || pool == gifts)
    });
    let captain = gifts.iter().all(|gift| {
        let a = text(&gift["gift_name"]).trim();
        let b = text(&gift["giftName"]).trim();
        (a.is_empty() || b.is_empty() || a == b) && captain_gift(if a.is_empty() { b } else { a })
    });
    (consistent && captain).then_some(gifts.as_slice())
}

/// 供引擎筛选本轮奖品，保留所选列表中全部非空名称。即使关键词在展示摘要之外，也要参与匹配。
/// 多个列表或名称字段是否冲突由参与前的复核流程另行判断。
pub(crate) fn filter_awards(v: &Value) -> String {
    let names = red_gifts(v).into_iter().flatten()
        .map(|gift| first(&[&gift["gift_name"], &gift["giftName"]]))
        .filter(|name| !name.is_empty()).collect::<Vec<_>>();
    if names.is_empty() { text(&v["intimacy_desc"]).trim().into() } else { names.join("、") }
}

// 历史摘要只查看前十二项，分别限制单个名称和整段文字的长度。没有可用奖品名时改用亲密度说明。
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

// 优先从开奖响应奖项中选取官方图片地址。未经校验的链接不进入账本，也不会被通知请求。
pub(crate) fn award_image_item(item: &Value) -> Option<String> {
    ["gift_pic", "giftPic", "award_pic", "awardPic", "pic"]
        .into_iter()
        .find_map(|key| crate::medal_avatar::normalize_url(text(&item[key]).trim()))
}

pub(crate) fn award_image(v: &Value) -> Option<String> {
    for key in ["awards", "award_list", "awardList"] {
        let awards = &v[key];
        if let Some(items) = awards.as_array() {
            if let Some(url) = items.iter().find_map(award_image_item) { return Some(url); }
        } else if let Some(items) = awards.as_object() {
            if let Some(url) = items.values().find_map(award_image_item) { return Some(url); }
        }
    }
    award_image_item(v)
}

fn requirement(kind: &str, v: &Value) -> String {
    let hint = first(&[
        &v["require_text"],
        &v["requireText"],
        &v["join_requirement_text"],
    ]);
    if kind == "red" && v["join_requirement"] == 2 && v["receive_type"] != 1 {
        // 引擎写入的空值表示本轮未能确认本人资格。旧数据没有该字段时，只描述活动要求。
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

/// 天选的参与方式以 join_type_text 为准；缺失时只为可确定的已知类型提供简短说明。
/// 直接参与（0）没有额外文案时只记明确状态，不写入无信息量的展示标签。
fn method(kind: &str, v: &Value) -> (String, bool) {
    if kind != "anchor" {
        return (String::new(), false);
    }
    let hint = first(&[&v["join_type_text"]]);
    if !hint.is_empty() {
        return (bounded(hint, 96), false);
    }
    match v["join_type"].as_u64() {
        Some(0) => (String::new(), true),
        Some(1) => ("赠送礼物".into(), false),
        Some(2) => ("预约当前挂载的游戏".into(), false),
        _ => (String::new(), false),
    }
}

impl LotteryInfo {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// 从单次响应提取展示字段。天选记录奖品份数，红包另记发包人、奖池和类型，个人奖项留给判奖流程填写。
    pub fn capture(kind: &str, host: &str, v: &Value) -> Self {
        let (method, direct_join) = method(kind, v);
        let mut info = Self {
            host: bounded(host, 40),
            requirement: requirement(kind, v),
            method,
            direct_join,
            ..Self::default()
        };
        if kind == "red" {
            info.red_start_at = api_start_time(v)
                .or_else(|| v["_start_at"].as_u64().filter(|&seconds| seconds > 0));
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
            // 亲密度红包不提供奖品图；其他红包只记录响应提供且通过官方 CDN 校验的 icon_url。
            if info.red_title() != Some(INTIMACY_TITLE) {
                info.prize_image_url = crate::medal_avatar::normalize_url(text(&v["icon_url"]).trim());
            }
        } else if kind == "anchor" && num(&v["award_num"]) > 0 {
            info.awards = format!("{} 份", num(&v["award_num"]));
        }
        if kind == "anchor" {
            info.prize_image_url = award_image(v);
        }
        info
    }

    pub(crate) fn can_match_red_title(search: &str) -> bool {
        [INTIMACY_TITLE, BATTERY_TITLE, CAPTAIN_TITLE].iter().any(|title| title.contains(search))
    }

    /// 自定义标题继续按原文展示。历史搜索与卡片使用相同的推断条件。
    pub(crate) fn derived_red_title(&self, original: &str) -> Option<&'static str> {
        match original {
            "" | "人气红包" | "红包" => self.red_title(),
            _ => None,
        }
    }

    /// 优先使用已记录的类型线索。旧账本只剩奖池文案时，所有分项须指向同一类型才能据此推断。
    /// 省略数量的名称可以识别，带乘号时则必须能解析完整的整数，截断标记会让匹配失败。
    pub fn red_title(&self) -> Option<&'static str> {
        let pool_is = |matches: fn(&str) -> bool| {
            self.awards.split('、').all(|part| {
                let (name, count) = part.split_once('×').unwrap_or((part, "1"));
                matches(name.trim()) && count.parse::<u64>().is_ok()
            })
        };
        if self.intimacy || (!self.battery && pool_is(|s| matches!(s, "亲密度" | INTIMACY_TITLE))) {
            Some(INTIMACY_TITLE)
        } else if self.battery || pool_is(|s| matches!(s, "电池" | BATTERY_TITLE)) {
            Some(BATTERY_TITLE)
        } else if pool_is(captain_gift) {
            Some(CAPTAIN_TITLE)
        } else {
            None
        }
    }

    /// 同一场次的列表、详情和推送可能互缺字段。保留接收方已有的文案和明确零价，补齐其余展示信息。
    /// 明确的红包类型可替换推断值，双方都只提供线索时才合并线索。参与和本人中奖证据由账本及判奖流程维护。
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
        if self.red_title() == Some(INTIMACY_TITLE) {
            self.prize_image_url = None;
        } else if self.prize_image_url.is_none() {
            self.prize_image_url.clone_from(&other.prize_image_url);
        }
        if self.total_price.is_none() {
            self.total_price = other.total_price;
        }
        if self.red_start_at.is_none() {
            self.red_start_at = other.red_start_at;
        }
        if self.requirement.is_empty() {
            self.requirement.clone_from(&other.requirement);
        }
        if self.method.is_empty() && !self.direct_join {
            self.method.clone_from(&other.method);
            self.direct_join = other.direct_join;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 既检查旧记录的读写兼容性，也固定证据强弱顺序，防止重排枚举后改变重复判奖的结果。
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
        assert_eq!(missing.prize_image_url, None);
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

    #[test]
    fn winner_notice_image_uses_prize_pic_or_red_icon_but_not_intimacy() {
        let anchor = LotteryInfo::capture("anchor", "", &json!({
            "award_num":1,
            "awards":[{"award_name":"限定周边","gift_pic":"https://s1.hdslb.com/bfs/live/gift.png"}]
        }));
        assert_eq!(anchor.prize_image_url.as_deref(), Some("https://s1.hdslb.com/bfs/live/gift.png"));

        let red = LotteryInfo::capture("red", "", &json!({"rp_type":3,"icon_url":"https://elsewhere.invalid/not-used.png"}));
        assert_eq!(red.prize_image_url, None, "不得为开奖响应没有提供的图片编造地址");

        let red_icon = LotteryInfo::capture("red", "", &json!({
            "rp_type":3,"icon_url":"//i0.hdslb.com/bfs/live/red.png"
        }));
        assert_eq!(red_icon.prize_image_url.as_deref(), Some("https://i0.hdslb.com/bfs/live/red.png"));
        let untrusted_icon = LotteryInfo::capture("red", "", &json!({
            "rp_type":3,"icon_url":"https://elsewhere.invalid/red.png"
        }));
        assert_eq!(untrusted_icon.prize_image_url, None);

        let intimacy = LotteryInfo::capture("red", "", &json!({"rp_type":4,"awards":[{"gift_name":"亲密度"}]}));
        assert_eq!(intimacy.red_title(), Some(INTIMACY_TITLE));
        assert_eq!(intimacy.prize_image_url, None);

        let mut inferred_intimacy = LotteryInfo::capture("red", "", &json!({"intimacy_desc":"亲密度红包"}));
        let generic_red = LotteryInfo::capture("red", "", &json!({"awards":[{"gift_name":"星星"}]}));
        inferred_intimacy.fill_missing(&generic_red);
        assert_eq!(inferred_intimacy.red_title(), Some(INTIMACY_TITLE));
        assert_eq!(inferred_intimacy.prize_image_url, None);

        // 旧账本没有图片字段仍可读取；后续确认亲密度红包时清掉早先的通用红包图。
        let mut legacy: LotteryInfo = serde_json::from_str(r#"{"awards":"亲密度×12"}"#).unwrap();
        legacy.prize_image_url = Some("https://i0.hdslb.com/bfs/live/legacy.png".into());
        legacy.fill_missing(&intimacy);
        assert_eq!(legacy.prize_image_url, None);
    }

    // 取自真实天选响应：资格是关注主播，但参与方式还要求预约当前挂载的游戏。
    #[test]
    fn anchor_method_is_kept_apart_from_qualification() {
        let raw = json!({
            "id": 16674128, "join_type": 2, "require_type": 1, "require_value": 0,
            "require_text": "关注主播", "join_type_text": "用户在本直播间预约当前挂载游戏",
            "award_name": "bilibili限定周边（随机", "award_num": 1, "gift_num": 0
        });
        let info = LotteryInfo::capture("anchor", "弥月Mizuki", &raw);
        assert_eq!(info.requirement, "关注主播");
        assert_eq!(info.method, "用户在本直播间预约当前挂载游戏");
        assert_eq!(info.awards, "1 份");

        let reserve = LotteryInfo::capture("anchor", "", &json!({"join_type": 2, "require_type": 1}));
        assert_eq!(reserve.requirement, "需要关注主播");
        assert_eq!(reserve.method, "预约当前挂载的游戏");
        let gift = LotteryInfo::capture("anchor", "", &json!({"join_type": 1, "require_type": 1}));
        assert_eq!(gift.method, "赠送礼物");
        let direct = LotteryInfo::capture("anchor", "", &json!({"join_type": 0, "require_type": 1}));
        assert!(direct.method.is_empty());

        // 旧账本没有 method/direct_join 字段；新账本保留已经记录的方式，不被稀疏响应覆盖。
        let legacy: LotteryInfo = serde_json::from_str("{}").unwrap();
        assert!(legacy.method.is_empty() && !legacy.direct_join);

        // require_type 自带的兜底资格已非空，合并只补真正缺失的字段。
        let mut sparse = LotteryInfo::capture("anchor", "", &json!({"require_type": 1}));
        assert!(sparse.method.is_empty());
        sparse.fill_missing(&info);
        assert_eq!(sparse.requirement, "需要关注主播");
        assert_eq!(sparse.method, info.method);
        let mut missing = LotteryInfo::capture("anchor", "", &json!({}));
        assert!(missing.requirement.is_empty());
        missing.fill_missing(&info);
        assert_eq!(missing.requirement, "关注主播");
        assert_eq!(missing.method, info.method);

        // 明确直接参与没有额外方式，不能从旧预约快照回填提示。
        let mut changed = LotteryInfo::capture("anchor", "", &json!({"join_type": 0, "require_type": 1}));
        assert!(changed.method.is_empty());
        changed.fill_missing(&info);
        assert_eq!(changed.requirement, "需要关注主播");
        assert!(changed.method.is_empty());
        let restored_direct: LotteryInfo =
            serde_json::from_slice(&serde_json::to_vec(&changed).unwrap()).unwrap();
        let mut sparse_again = LotteryInfo::capture("anchor", "", &json!({"require_type": 1}));
        sparse_again.fill_missing(&restored_direct);
        assert!(sparse_again.method.is_empty());

        // 带 method 但无新标记的旧记录仍可补全稀疏响应；未证实的别名不当作参与方式。
        let old_reserved: LotteryInfo =
            serde_json::from_str(r#"{"method":"用户在本直播间预约当前挂载游戏"}"#).unwrap();
        let mut from_legacy = LotteryInfo::capture("anchor", "", &json!({"require_type": 1}));
        from_legacy.fill_missing(&old_reserved);
        assert_eq!(from_legacy.method, old_reserved.method);
        let unverified = LotteryInfo::capture(
            "anchor",
            "",
            &json!({"joinType_text": "预约", "joinTypeText": "预约"}),
        );
        assert!(unverified.method.is_empty() && !unverified.direct_join);

        // 空的展示方式和默认标记不写入旧记录，明确的直接参与状态能随快照保存。
        let encoded = serde_json::to_value(&info).unwrap();
        assert_eq!(encoded["method"].as_str(), Some(info.method.as_str()));
        assert!(encoded.get("direct_join").is_none());
        let encoded_direct = serde_json::to_value(&restored_direct).unwrap();
        assert!(encoded_direct.get("method").is_none());
        assert_eq!(encoded_direct["direct_join"].as_bool(), Some(true));
        let round_trip: LotteryInfo = serde_json::from_slice(&serde_json::to_vec(&info).unwrap()).unwrap();
        assert_eq!(round_trip, info);

        let long = LotteryInfo::capture("anchor", "", &json!({"join_type_text": "预".repeat(500)}));
        assert_eq!(long.method.chars().count(), 97);
    }
}
