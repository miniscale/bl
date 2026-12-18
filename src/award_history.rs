//! 天选房间接口换场后，仍可从账号的中奖历史核对原场次。
//! 历史里只有中奖记录。未找到目标场次或提前停止翻页，都不能据此判定未中。
use super::*;

// 候选以活动编号索引，同时保留房间、主播和本场补查截止秒。编号有歧义时整项排除，不猜测归属。
#[derive(Clone, Copy)]
pub(super) struct Candidate {
    room: u64,
    anchor: u64,
    deadline: u64,
}

/// 只选当前账号已到开奖时间、仍在补查期的天选。用已核实的房间建立抽奖编号到房间和主播的映射，
/// 以便历史条目省略房间号时仍能定位账本记录，并核对条目中可能附带的主播编号。
pub(super) fn candidates<'a>(rows: impl IntoIterator<Item = &'a Record>, rooms: &[Room], uid: u64, time: u64) -> HashMap<u64, Candidate> {
    let mut eligible = rows.into_iter().filter(|r| r.uid == uid && r.kind == "anchor" && r.end <= time
        && r.awaiting_result() && !r.result_expired(time)).peekable();
    if eligible.peek().is_none() { return HashMap::new(); }
    let anchors: HashMap<_, _> = rooms.iter().filter(|r| r.checked && r.anchor > 0)
        .map(|r| (r.id, r.anchor)).collect();
    let mut result = HashMap::new();
    let mut seen = HashSet::new();
    for row in eligible {
        // 先查重再核对房间。即使另一个房间尚未核实，重号也会撤销先前匹配，后续不再补回。
        if !seen.insert(row.id) { result.remove(&row.id); continue; }
        if let Some(&anchor) = anchors.get(&row.room) {
            result.insert(row.id, Candidate { room: row.room, anchor, deadline: row.result_deadline() });
        }
    }
    result
}

// 获奖账号必须明确匹配。主播和房间号可以缺省，但只要返回，就要逐一核对。
fn matches_owner(entry: &Value, uid: u64, candidate: Candidate) -> bool {
    lottery_result::positive(&entry["uid"]) == Some(uid)
        && entry.get("anchor_uid").is_none_or(|v| lottery_result::positive(v) == Some(candidate.anchor))
        && check_red_room(entry, candidate.room).is_ok()
}

// 同页候选各有截止时间，统一使用这一页的发送秒，不在遍历或等待队列时重新读时钟。
fn match_sent_entry(entry: &Value, uid: u64, pending: &HashMap<u64, Candidate>, sent: u64) -> Option<(u64,u64)> {
    let id = lottery_result::positive(&entry["id"])?;
    let candidate = *pending.get(&id)?;
    (sent < candidate.deadline && matches_owner(entry,uid,candidate)).then_some((id,candidate.room))
}

/// 单独返回最近一次进入发送阶段的时间。即使后续页失败，调度器也能区分已发请求和发送前取消。
pub(super) async fn recover(api: Api, uid: u64, pending: HashMap<u64, Candidate>, results: mpsc::Sender<Work>) -> (Option<u64>, Result<()>) {
    let outcome = recover_pages(&api, uid, pending, results).await;
    (api.result_sent_at(), outcome)
}

// 最多读前三页，按当前未命中集合匹配结果并确定最晚截止。成功入队后再移除候选，任一页失败就结束本轮。
async fn recover_pages(api: &Api, uid: u64, mut pending: HashMap<u64, Candidate>, results: mpsc::Sender<Work>) -> Result<()> {
    for page in 1..=3 {
        // 每页发送前重新检查补查开关。关闭开关后，已发出这一页的有效结果仍可入队。
        // 一页可能覆盖多个场次，最晚截止时间决定能否发请求。逐项核对时用本页发送时刻，
        // 因此排队时已过期的场次会被跳过，等待响应期间才过期的场次仍可采纳中奖证据。
        api.check_uid(uid)?;
        let Some(deadline) = pending.values().map(|c|c.deadline).max() else {break;};
        let data = api.before(deadline).award_history(page).await?;
        let sent = api.result_sent_at().context("未记录中奖历史请求发送时间")?;
        let list = data["list"].as_array().context("天选中奖记录缺少列表")?;
        let pages = data["page_count"].as_u64().or_else(|| data["page_count"].as_str()?.parse().ok()).context("中奖记录页数无效")?;
        for entry in list {
            let Some((id,room)) = match_sent_entry(entry,uid,&pending,sent) else {continue;};
            // 仅构造本人这一项，显式标为不完整。交给统一判奖流程后，同一编号不再跨页重复投递。
            let value = json!({"id":id,"award_users":[{"uid":uid}],"proof_complete":false});
            results.send(Work::Result{room,kind:"anchor".into(),value}).await.context("结果队列已关闭")?;
            pending.remove(&id);
        }
        if page >= pages || pending.is_empty() {break;}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // 两场截止相差一秒，固定每页发送秒来验证开区间边界，响应和消费时间不参与这项匹配。
    #[test]
    fn sent_page_checks_individual_deadlines_even_after_response_is_late() {
        let c=Candidate{room:12,anchor:99,deadline:1000};
        let pending=HashMap::from([(3,c),(4,Candidate{deadline:1001,..c})]);
        let list=[json!({"uid":1,"id":3}),json!({"uid":1,"id":4})];
        let matches=|sent|list.iter().filter_map(|v|match_sent_entry(v,1,&pending,sent)).collect::<Vec<_>>();
        assert_eq!(matches(999),[(3,12),(4,12)]);
        assert_eq!(matches(1000),[(4,12)]);
        assert!(matches(1001).is_empty());
    }

    // 允许省略房间和主播，但本人 UID 绝不可省略；任一已给出的身份字段冲突都使证据失效。
    #[test]
    fn history_never_credits_another_viewer_or_host() {
        let c=Candidate{room:12,anchor:99,deadline:1000};
        assert!(matches_owner(&json!({"uid":"1","anchor_uid":99}),1,c));
        for entry in [json!({}),json!({"uid":2}),json!({"uid":1,"anchor_uid":98}),json!({"uid":1,"room_id":13})] {
            assert!(!matches_owner(&entry,1,c));
        }
    }
}
