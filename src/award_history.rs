//! 只将本账号、本场次的中奖记录交给已有判奖流程，翻页结束不能证明未中。
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Candidate {
    room: u64,
    anchor: u64,
    deadline: u64,
}

pub(super) fn candidates(rows: &[Record], rooms: &[Room], uid: u64, time: u64) -> HashMap<u64, Candidate> {
    let anchors: HashMap<_, _> = rooms.iter().filter(|r| r.checked && r.anchor > 0)
        .map(|r| (r.id, r.anchor)).collect();
    let mut result = HashMap::new();
    let mut seen = HashSet::new();
    for row in rows.iter().filter(|r| r.uid == uid && r.kind == "anchor" && r.end <= time
        && r.awaiting_result() && !r.result_expired(time)) {
        // 同一 ID 匹配多个房间时不猜测归属。
        if !seen.insert(row.id) { result.remove(&row.id); continue; }
        if let Some(&anchor) = anchors.get(&row.room) {
            result.insert(row.id, Candidate { room: row.room, anchor, deadline: row.result_deadline() });
        }
    }
    result
}

fn matches_owner(entry: &Value, uid: u64, candidate: Candidate) -> bool {
    lottery_result::positive(&entry["uid"]) == Some(uid)
        && entry.get("anchor_uid").is_none_or(|v| lottery_result::positive(v) == Some(candidate.anchor))
        && check_red_room(entry, candidate.room).is_ok()
}

pub(super) async fn recover(api: Api, uid: u64, mut pending: HashMap<u64, Candidate>, results: mpsc::Sender<Work>, config: RuntimeConfig) -> Result<()> {
    for page in 1..=3 {
        if !config.lock().unwrap().result_check_enabled {break;}
        api.check_uid(uid)?;
        let Some(deadline) = pending.values().map(|c|c.deadline).max() else {break;};
        let data = api.before(deadline).award_history(page).await?;
        let list = data["list"].as_array().context("天选中奖记录缺少列表")?;
        let pages = data["page_count"].as_u64().or_else(|| data["page_count"].as_str()?.parse().ok()).context("中奖记录页数无效")?;
        for entry in list {
            let Some(id) = lottery_result::positive(&entry["id"]) else { continue; };
            let Some(&candidate) = pending.get(&id) else { continue; };
            if now() >= candidate.deadline || !matches_owner(entry,uid,candidate) {continue;}
            let value = json!({"id":id,"award_users":[{"uid":uid}],"proof_complete":false});
            results.send(Work::Result{room:candidate.room,kind:"anchor".into(),value}).await.context("结果队列已关闭")?;
            pending.remove(&id);
        }
        if page >= pages || pending.is_empty() {break;}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_never_credits_another_viewer_or_host() {
        let c=Candidate{room:12,anchor:99,deadline:1000};
        assert!(matches_owner(&json!({"uid":"1","anchor_uid":99}),1,c));
        for entry in [json!({}),json!({"uid":2}),json!({"uid":1,"anchor_uid":98}),json!({"uid":1,"room_id":13})] {
            assert!(!matches_owner(&entry,1,c));
        }
    }
}
