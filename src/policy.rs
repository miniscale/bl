//! 免费参与的保守判定及开奖时间换算。
//!
//! 必要字段缺失、类型异常或条件未知时返回错误，而不是将其视为免费。
//! 返回的布尔值仅表示是否需要关注，不能替代官方对账号资格的最终校验。
use serde_json::Value;
use crate::api::{num,text};

/// 日志分类使用类型；中文只在展示边界生成，不参与跨模块判断。
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Condition {AnchorGift,AnchorFees,Share,RedPaid,Fans,RedFees,Purchase,Unavailable,PaidHint}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum UnsafeData {AnchorJoin,AnchorFees,MissingQualification,UnknownQualification,Receive,RedType,Requirement,RedFees,Purchase,FansHint}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Rejection {Condition(Condition),Unsafe(UnsafeData)}
impl Rejection {
    pub fn is_condition(self)->bool {matches!(self,Self::Condition(_))}
}
impl std::fmt::Display for Rejection {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        let message=match self {
            Self::Condition(reason)=>match reason {
                Condition::AnchorGift=>"需要礼物参与，已跳过",Condition::AnchorFees=>"费用字段非零，已跳过",
                Condition::Share=>"需要官方分享，已跳过",Condition::RedPaid=>"红包需要付费，已跳过",
                Condition::Fans=>"未满足粉丝团资格，已跳过",Condition::RedFees=>"红包费用字段非零，已跳过",
                Condition::Purchase=>"红包需要购买，已跳过",Condition::Unavailable=>"红包当前不可参与",Condition::PaidHint=>"红包提示需要付费",
            },
            Self::Unsafe(reason)=>match reason {
                UnsafeData::AnchorJoin=>"需要礼物或参与方式未知，已跳过",UnsafeData::AnchorFees=>"费用字段非零或未知，已跳过",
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
fn numeric_fees(v:&Value,keys:&[&str])->bool {
    keys.iter().all(|key|v.get(*key).is_none_or(|x|x.as_u64().is_some()))&&keys.iter().any(|key|v[*key].as_u64().is_some_and(|n|n>0))
}
/// 确认天选无礼物费用且资格类型已知，返回是否要求关注主播。
pub fn anchor_free(v:&Value)->Result<bool,Rejection>{
    if v["join_type"].as_u64()!=Some(0) {return Err(rejection(v["join_type"].as_u64()==Some(1),Condition::AnchorGift,UnsafeData::AnchorJoin));}
    let fees=["gift_id","gift_price","gift_num","cur_gift_num"];
    if fees.iter().any(|k|v.get(*k).is_some_and(|x|x.as_u64()!=Some(0))) {return Err(rejection(numeric_fees(v,&fees),Condition::AnchorFees,UnsafeData::AnchorFees));}
    let kind=v["require_type"].as_u64().ok_or(Rejection::Unsafe(UnsafeData::MissingQualification))?;
    if kind>5 {return Err(Rejection::Unsafe(UnsafeData::UnknownQualification));}
    Ok(kind==1)
}
/// 核实红包领取方式、类型、费用及文字提示，返回是否需要关注。
/// fans 必须来自已确认的本人粉丝团资格；未知资格应由调用方传入 false。
pub fn red_free(v:&Value,fans:bool)->Result<bool,Rejection>{
    let requirement=v["join_requirement"].as_u64();let rp=v["rp_type"].as_u64();
    if v["receive_type"].as_u64()!=Some(0) {return Err(rejection(v["receive_type"].as_u64()==Some(1),Condition::Share,UnsafeData::Receive));}
    // 亲密度红包只允许无额外条件或已有团员资格，后者由下方统一核验。
    let intimacy=rp==Some(4)&&!text(&v["intimacy_desc"]).trim().is_empty();
    let no_follow=v.get("need_follow").is_none_or(|flag|*flag==false||*flag==0||*flag=="0");
    if !(matches!(rp,Some(0..=3))||(intimacy&&v["total_price"].as_u64()==Some(0)&&matches!(requirement,Some(0|2))&&no_follow)) {
        return Err(rejection(intimacy&&v["total_price"].as_u64().is_some_and(|n|n>0),Condition::RedPaid,UnsafeData::RedType));
    }
    if !(matches!(requirement,Some(0|1))||(requirement==Some(2)&&fans&&matches!(rp,Some(0|3|4)))) {
        return Err(rejection(requirement==Some(2)&&v["_fans"]==false&&matches!(rp,Some(0|3|4)),Condition::Fans,UnsafeData::Requirement));
    }
    // 兼容接口的两种命名，但存在的费用字段必须是数值零；字符串零也不当作费用证明。
    let fees=["join_type","joinType","gift_id","giftId","gift_price","giftPrice","gift_num","giftNum"];
    if fees.iter().any(|k|v.get(*k).is_some_and(|x|x.as_u64()!=Some(0))) {return Err(rejection(numeric_fees(v,&fees),Condition::RedFees,UnsafeData::RedFees));}
    let purchases=["need_buy","need_pay","need_join_fans_club","need_join_fan_club"];
    if purchases.iter().any(|k|v.get(*k).is_some_and(|x|!(*x==false||*x==0||*x=="0"))) {
        return Err(rejection(purchases.iter().all(|k|v.get(*k).is_none_or(|x|x.is_boolean()||x.as_u64().is_some()||x=="0"||x=="1")),Condition::Purchase,UnsafeData::Purchase));
    }
    if ["disable_text","disabled_text","disableText"].iter().any(|k|!text(&v[*k]).is_empty()) {return Err(Rejection::Condition(Condition::Unavailable));}
    let hint=format!("{} {} {}",text(&v["require_text"]),text(&v["requireText"]),text(&v["join_requirement_text"]));
    if ["投喂","购买","付费","送礼"].iter().any(|s|hint.contains(s)) {return Err(Rejection::Condition(Condition::PaidHint));}
    if (hint.contains("粉丝团")||hint.contains("入团"))&&!(requirement==Some(2)&&fans) {return Err(Rejection::Unsafe(UnsafeData::FansHint));}
    Ok(requirement==Some(1)||v["need_follow"]==true||num(&v["need_follow"])==1)
}
/// 以当前本地 Unix 秒为基准，生成可在队列中稳定使用的绝对开奖时间。
pub fn end_at(v:&Value)->u64 {end_at_at(v,crate::model::now())}
/// 有 end_time 时优先结合 current_time 修正时钟差，缺少服务端当前时间则直接采用 end_time。
/// 没有 end_time 时依次尝试剩余秒数，或开始时间与持续时长之和。
/// 时间信息不足时返回零；饱和运算避免异常大数溢出或已过期时间下溢。
pub fn end_at_at(v:&Value,now:u64)->u64{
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
    if current>0 {now.saturating_add(end.saturating_sub(current))}else{end}
}
// 验证未知条件不会被误放行为免费，且缺少起点的时长不能构成绝对截止时间。
#[cfg(test)]mod tests{
    use super::*;use serde_json::json;
    #[test]fn unknown_is_not_free(){assert!(anchor_free(&json!({})).is_err());assert!(red_free(&json!({}),false).is_err());}
    #[test]fn paid_blocked(){assert!(anchor_free(&json!({"join_type":0,"require_type":0,"gift_num":1})).is_err());}
    #[test]fn missing_start_is_not_an_absolute_deadline(){assert_eq!(end_at(&json!({"last_time":60})),0);}
    #[test]fn script_deadlines_are_relative_to_the_server_clock(){
        for v in [json!({"end_time":120,"current_timestamp":100}), json!({"endTime":120,"currentTime":100}), json!({"startTime":90,"lastTime":30,"currentTime":100}), json!({"time":"20"})] {
            assert_eq!(end_at_at(&v,500),520);
        }
    }
    #[test]fn red_fans(){let v=json!({"receive_type":0,"rp_type":3,"join_requirement":2});assert!(red_free(&v,false).is_err());assert!(red_free(&v,true).is_ok());}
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
