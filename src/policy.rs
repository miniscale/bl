//! 免费参与的保守判定及开奖时间换算。
//!
//! 天选和红包各自校验参与方式、费用和资格。可选的费用字段一旦出现就必须能确认免费。
//! `Ok(true)` 表示还需要核对关注关系。两种成功返回都不能替代服务端的账号资格校验。
use serde_json::Value;
use crate::api::{num,text};

/// 已确认的参与限制。引擎允许按用户的日志设置隐藏这类常规跳过记录。
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Condition {AnchorGift,AnchorReserve,AnchorFees,Share,RedPaid,Fans,RedFees,Purchase,Unavailable,PaidHint}
/// 数据缺失、无法解析或相互矛盾。引擎仍会跳过活动，同时保留可见的异常提示。
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum UnsafeData {AnchorJoin,AnchorFees,MissingQualification,UnknownQualification,Receive,RedType,Requirement,RedFees,Purchase,FansHint}
/// 分支判断依赖枚举，展示时再生成中文，便于调整文案而不改变日志分类。
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Rejection {Condition(Condition),Unsafe(UnsafeData)}
impl Rejection {
    pub fn is_condition(self)->bool {matches!(self,Self::Condition(_))}
}
impl std::fmt::Display for Rejection {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        let message=match self {
            Self::Condition(reason)=>match reason {
                Condition::AnchorGift=>"需要礼物参与，已跳过",
                Condition::AnchorReserve=>"需预约当前挂载的游戏，暂不支持自动参与，已跳过",
                Condition::AnchorFees=>"费用字段非零，已跳过",
                Condition::Share=>"需要官方分享，已跳过",Condition::RedPaid=>"红包需要付费，已跳过",
                Condition::Fans=>"未满足粉丝团资格，已跳过",Condition::RedFees=>"红包费用字段非零，已跳过",
                Condition::Purchase=>"红包需要购买，已跳过",Condition::Unavailable=>"红包当前不可参与",Condition::PaidHint=>"红包提示需要付费",
            },
            Self::Unsafe(reason)=>match reason {
                UnsafeData::AnchorJoin=>"参与方式缺失或未知，已跳过",UnsafeData::AnchorFees=>"费用字段非零或未知，已跳过",
                UnsafeData::MissingQualification=>"资格字段缺失",UnsafeData::UnknownQualification=>"未知资格条件",
                UnsafeData::Receive=>"需要官方分享或领取方式未知",UnsafeData::RedType=>"红包类型不能确认免费",
                UnsafeData::Requirement=>"粉丝团资格未确认或参与条件未知",UnsafeData::RedFees=>"红包费用字段非零或未知",
                UnsafeData::Purchase=>"红包包含购买条件",UnsafeData::FansHint=>"粉丝团提示与资格不一致",
            },
        };f.write_str(message)
    }
}
impl std::error::Error for Rejection {}
fn rejection(ordinary:bool,condition:Condition,unsafe_data:UnsafeData)->Rejection {
    if ordinary {Rejection::Condition(condition)} else {Rejection::Unsafe(unsafe_data)}
}
// 调用方已决定跳过。仅当所有已给出的费用都是无符号整数且至少一项为正时，
// 才能把原因归为明确收费。混有空值或字符串时仍要报告数据异常。
fn numeric_fees(v:&Value,keys:&[&str])->bool {
    keys.iter().all(|key|v.get(*key).is_none_or(|x|x.as_u64().is_some()))&&keys.iter().any(|key|v[*key].as_u64().is_some_and(|n|n>0))
}
// 显式关注标志必须是可识别的布尔值；未知值不能回退为 false 放行参与。
// 字段缺失仍表示接口未提供该附加条件，由 join_requirement 等结构化条件决定。
fn explicit_need_follow(v:&Value)->Result<Option<bool>,Rejection> {
    let Some(flag)=v.get("need_follow") else {return Ok(None);};
    if let Some(value)=flag.as_bool() {return Ok(Some(value));}
    if flag.as_u64()==Some(0)||flag.as_str()==Some("0") {return Ok(Some(false));}
    if flag.as_u64()==Some(1)||flag.as_str()==Some("1") {return Ok(Some(true));}
    Err(Rejection::Unsafe(UnsafeData::Requirement))
}
/// 确认天选参与方式免费、无礼物费用且资格类型已知，返回是否要求关注主播。
/// join_type：0 直接参与，1 赠送礼物，2 预约当前挂载的游戏。只有 0 继续核验；
/// 1 和 2 是已确认但本程序不自动执行的参与方式，其余值或非数值资料仍按未知处理。
pub fn anchor_free(v:&Value)->Result<bool,Rejection>{
    match v["join_type"].as_u64() {
        Some(0)=>{},
        Some(1)=>return Err(Rejection::Condition(Condition::AnchorGift)),
        Some(2)=>return Err(Rejection::Condition(Condition::AnchorReserve)),
        _=>return Err(Rejection::Unsafe(UnsafeData::AnchorJoin)),
    }
    let fees=["gift_id","gift_price","gift_num","cur_gift_num"];
    if fees.iter().any(|k|v.get(*k).is_some_and(|x|x.as_u64()!=Some(0))) {return Err(rejection(numeric_fees(v,&fees),Condition::AnchorFees,UnsafeData::AnchorFees));}
    // 只接受数值型 0 至 5，字符串零也不放行。关注返回给引擎处理，其余资格仍由服务端最终核验。
    // 用户配置中的勋章、大航海、等级过滤只负责提前跳过，不证明当前账号已满足资格。
    let kind=v["require_type"].as_u64().ok_or(Rejection::Unsafe(UnsafeData::MissingQualification))?;
    if kind>5 {return Err(Rejection::Unsafe(UnsafeData::UnknownQualification));}
    Ok(kind==1)
}
/// 核实红包领取方式、类型、费用及文字提示，返回是否需要关注。
/// fans 必须来自已确认的本人粉丝团资格；未知资格应由调用方传入 false。
pub fn red_free(v:&Value,fans:bool)->Result<bool,Rejection>{
    let requirement=v["join_requirement"].as_u64();let rp=v["rp_type"].as_u64();
    if v["receive_type"].as_u64()!=Some(0) {return Err(rejection(v["receive_type"].as_u64()==Some(1),Condition::Share,UnsafeData::Receive));}
    let need_follow=explicit_need_follow(v)?;
    // 类型 4 还要有非空亲密度说明、数值零总价，且不能附带关注要求。
    // 所有类型都允许省略 need_follow，但显式值必须已由上面的严格解析确认。
    let intimacy=rp==Some(4)&&!text(&v["intimacy_desc"]).trim().is_empty();
    let no_follow=need_follow.is_none_or(|flag|!flag);
    // 类型 5 沿用关注主播的规则，仅接受明确要求关注的上舰奖池。领取方式、费用和购买提示均须独立通过。
    let captain=rp==Some(5)&&requirement==Some(1)&&crate::lottery_info::captain_pool(v).is_some();
    if !(matches!(rp,Some(0..=3))||captain||(intimacy&&v["total_price"].as_u64()==Some(0)&&matches!(requirement,Some(0|2))&&no_follow)) {
        return Err(rejection(intimacy&&v["total_price"].as_u64().is_some_and(|n|n>0),Condition::RedPaid,UnsafeData::RedType));
    }
    // 团员条件仅适用于类型 0、3、4，且须确认本人已入团。传入的 false 也可能代表未知，
    // 因此只有列表或详情明确标记 _fans 为 false 才能归为普通的资格不符。
    if !(matches!(requirement,Some(0|1))||(requirement==Some(2)&&fans&&matches!(rp,Some(0|3|4)))) {
        return Err(rejection(requirement==Some(2)&&v["_fans"]==false&&matches!(rp,Some(0|3|4)),Condition::Fans,UnsafeData::Requirement));
    }
    // 兼容接口的两种命名，但存在的费用字段必须是数值零；字符串零也不当作费用证明。
    let fees=["join_type","joinType","gift_id","giftId","gift_price","giftPrice","gift_num","giftNum"];
    if fees.iter().any(|k|v.get(*k).is_some_and(|x|x.as_u64()!=Some(0))) {return Err(rejection(numeric_fees(v,&fees),Condition::RedFees,UnsafeData::RedFees));}
    // 缺省购买开关不构成限制。出现时只接受 false、数值零或字符串零，其他值全部拒绝。
    // 可识别的开启值归为普通条件，格式未知值归为异常；两者都不能作为免费依据。
    let purchases=["need_buy","need_pay","need_join_fans_club","need_join_fan_club"];
    if purchases.iter().any(|k|v.get(*k).is_some_and(|x|!(*x==false||*x==0||*x=="0"))) {
        return Err(rejection(purchases.iter().all(|k|v.get(*k).is_none_or(|x|x.is_boolean()||x.as_u64().is_some()||x=="0"||x=="1")),Condition::Purchase,UnsafeData::Purchase));
    }
    // 文字提示只用于补充拦截。即使结构化字段已通过，也不能忽略停用、付费或入团提示。
    if ["disable_text","disabled_text","disableText"].iter().any(|k|!text(&v[*k]).is_empty()) {return Err(Rejection::Condition(Condition::Unavailable));}
    let hint=format!("{} {} {}",text(&v["require_text"]),text(&v["requireText"]),text(&v["join_requirement_text"]));
    if ["投喂","购买","付费","送礼"].iter().any(|s|hint.contains(s)) {return Err(Rejection::Condition(Condition::PaidHint));}
    if (hint.contains("粉丝团")||hint.contains("入团"))&&!(requirement==Some(2)&&fans) {return Err(Rejection::Unsafe(UnsafeData::FansHint));}
    Ok(requirement==Some(1)||need_follow==Some(true))
}
/// 按调用时的本机 Unix 秒换算。需要排队时，由调用方在入队前固定换算结果。
pub fn end_at(v:&Value)->u64 {end_at_at(v,crate::model::now())}
/// 先取非零结束时间，再尝试相对秒数 time，最后用非零起点和时长推算，缺一则返回零。
/// time 直接加到传入的 now 上，即使值为零或解析失败也会得到 now，按已到期处理。
/// 绝对时间有服务端时钟时才换算到本地，保留已过期的秒数，便于按原开奖时间计算补查窗口。
pub fn end_at_at(v:&Value,now:u64)->u64{
    // 下划线字段缺失或为 null 才改读驼峰字段。当前时间解析为零时还可尝试 current_timestamp。
    let field=|a:&str,b:&str|num(v.get(a).filter(|x| !x.is_null()).unwrap_or(&v[b]));
    let current=match field("current_time","currentTime") {0=>num(&v["current_timestamp"]),t=>t};
    let end=match field("end_time","endTime") {
        0 if !v["time"].is_null()=>return now.saturating_add(num(&v["time"])),
        0=>{
            let start=field("start_time","startTime");let duration=field("last_time","lastTime");
            if start==0||duration==0{return 0;}
            start.saturating_add(duration)
        },
        t=>t,
    };
    // 先比较再相减，以饱和加减处理本地时钟接近零或整数上限的情况。
    if current==0 {end}
    else if end>=current {now.saturating_add(end-current)}
    else {now.saturating_sub(current-end)}
}
// 验证未知条件不会被误放行为免费，且缺少起点的时长不能构成绝对截止时间。
#[cfg(test)]mod tests{
    use super::*;use serde_json::json;
    #[test]fn unknown_is_not_free(){assert!(anchor_free(&json!({})).is_err());assert!(red_free(&json!({}),false).is_err());}
    #[test]fn paid_blocked(){assert!(anchor_free(&json!({"join_type":0,"require_type":0,"gift_num":1})).is_err());}
    // 真实天选响应里 join_type=2 与 require_type=1 同时出现：关注只是资格条件，预约游戏才是参与方式。
    #[test]fn anchor_join_methods_are_classified_separately_from_qualification(){
        let raw=|join_type:Value|json!({"join_type":join_type,"require_type":1,"require_value":0,"require_text":"关注主播","gift_id":0,"gift_price":0,"gift_num":0,"cur_gift_num":0});
        assert!(matches!(anchor_free(&raw(json!(0))),Ok(true)));
        let gift=anchor_free(&raw(json!(1))).unwrap_err();
        assert!(matches!(gift,Rejection::Condition(Condition::AnchorGift)),"{gift}");
        let reserve=anchor_free(&raw(json!(2))).unwrap_err();
        assert!(matches!(reserve,Rejection::Condition(Condition::AnchorReserve)),"{reserve}");
        assert_eq!(reserve.to_string(),"需预约当前挂载的游戏，暂不支持自动参与，已跳过");
        for unknown in [raw(json!(3)),raw(json!("0")),raw(json!(null)),json!({"require_type":1})] {
            let error=anchor_free(&unknown).unwrap_err();
            assert!(matches!(error,Rejection::Unsafe(UnsafeData::AnchorJoin)),"{unknown} -> {error}");
            assert_eq!(error.to_string(),"参与方式缺失或未知，已跳过");
        }
    }
    #[test]fn missing_start_is_not_an_absolute_deadline(){assert_eq!(end_at(&json!({"last_time":60})),0);}
    // 让本机与服务端时钟相差 400 秒，四种时间表示都应只剩 20 秒。
    #[test]fn script_deadlines_are_relative_to_the_server_clock(){
        for v in [json!({"end_time":120,"current_timestamp":100}), json!({"endTime":120,"currentTime":100}), json!({"startTime":90,"lastTime":30,"currentTime":100}), json!({"time":"20"})] {
            assert_eq!(end_at_at(&v,500),520);
        }
    }
    // 同时检查未来、当秒和过去；过期活动不能被钳成“现在”而获得新补查窗口，两端溢出则饱和处理。
    #[test]fn server_clock_preserves_past_deadlines_and_saturates_both_directions(){
        let at=|end:u64,current:u64,local:u64|end_at_at(&json!({"end_time":end,"current_time":current}),local);
        assert_eq!(at(100000,190000,190000),100000);
        assert_eq!(at(90,100,500),490);
        assert_eq!(at(100,100,500),500);
        assert_eq!(at(110,100,500),510);
        assert_eq!(at(10,100,80),0);
        assert_eq!(at(110,100,u64::MAX-1),u64::MAX);
        assert_eq!(at(110,0,500),110);
    }
    #[test]fn red_fans(){let v=json!({"receive_type":0,"rp_type":3,"join_requirement":2});assert!(red_free(&v,false).is_err());assert!(red_free(&v,true).is_ok());}
    #[test]fn red_need_follow_is_strict_for_all_supported_types(){
        for rp in 0..=3 {
            let base=json!({"receive_type":0,"rp_type":rp,"join_requirement":0});
            assert_eq!(red_free(&base,false),Ok(false),"missing rp_type={rp}");
            for value in [json!(false),json!(0),json!("0")] {
                let mut v=base.clone();v["need_follow"]=value;assert_eq!(red_free(&v,false),Ok(false),"{v}");
            }
            for value in [json!(true),json!(1),json!("1")] {
                let mut v=base.clone();v["need_follow"]=value;assert_eq!(red_free(&v,false),Ok(true),"{v}");
            }
            for value in [json!(null),json!(2),json!(-1),json!("2"),json!("true"),json!([]),json!({})] {
                let mut v=base.clone();v["need_follow"]=value;let error=red_free(&v,false).unwrap_err();
                assert!(matches!(error,Rejection::Unsafe(UnsafeData::Requirement)),"rp_type={rp} {v} -> {error}");
            }
        }
    }
    #[test]fn red_need_follow_strictness_applies_to_captain_pool(){
        for value in [json!(null),json!(2),json!("unknown"),json!([])] {
            let mut v=json!({"receive_type":0,"rp_type":5,"join_requirement":1,"sender_uid":7,"awards":[{"gift_name":"1折上舰"}]});
            v["need_follow"]=value;let error=red_free(&v,false).unwrap_err();
            assert!(matches!(error,Rejection::Unsafe(UnsafeData::Requirement)),"{v} -> {error}");
        }
        let base=json!({"receive_type":0,"rp_type":5,"join_requirement":1,"sender_uid":7,"awards":[{"gift_name":"1折上舰"}]});
        assert_eq!(red_free(&base,false),Ok(true));
        for value in [json!(false),json!(0),json!("0"),json!(true),json!(1),json!("1")] {
            let mut v=base.clone();v["need_follow"]=value;assert_eq!(red_free(&v,false),Ok(true),"{v}");
        }
    }
    // 每次只修改合法样本的一个字段，防止某个条件提前拒绝而掩盖其他检查失效。
    #[test]fn intimacy_requires_free_details_and_no_additional_follow(){
        let mut v=json!({"receive_type":0,"rp_type":4,"join_requirement":0,"intimacy_desc":"亲密度红包","total_price":0});
        assert_eq!(red_free(&v,false),Ok(false));
        for (field,value) in [("join_requirement",json!(1)),("need_follow",json!(true)),("need_follow",json!(1)),("need_follow",json!("1")),("need_follow",json!(null)),("intimacy_desc",json!("  ")),("total_price",json!("0")),("total_price",json!(1)),("need_pay",json!(true)),("disableText",json!("需要购买灯牌"))] {
            let mut denied=v.clone();denied[field]=value;assert!(red_free(&denied,true).is_err(),"{denied}");
        }
        v["join_requirement"]=json!(2);assert!(red_free(&v,false).is_err());assert_eq!(red_free(&v,true),Ok(false));
        v["need_follow"]=json!(true);assert!(red_free(&v,true).is_err());
    }
}
