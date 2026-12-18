//! 参与处理循环在空闲时逐条检查到期关注，与参与共用账本和监控请求队列。
//! 只有本程序确认成功的新增关注可创建任务。后续活动需要同一关注时只延长已有任务。
use super::*;
use std::sync::atomic::AtomicU64;

// 关注请求可能长时间排队。原有写入检查通过后再按当时的开关记录本机 Unix 秒。
// 零表示本次没有登记时间。调用方还要等关注成功才能把非零时间写进账本。
pub(super) fn observe_send(api: &Api, cfg: &RuntimeConfig) -> (Api, Arc<AtomicU64>) {
    let created = Arc::new(AtomicU64::new(0));
    let timestamp = created.clone();
    let cfg = cfg.clone();
    let api = api.with_additional_write_guard(Arc::new(move || {
        if cfg.lock().unwrap().auto_unfollow {
            timestamp.store(now(), Ordering::Relaxed);
        }
        Ok(())
    }));
    (api, created)
}

// 没有关注时直接结案。仍在关注时要求明确的目标、允许的关系类型，且未被标为特别关注。
// 数据不足或关系已改变时返回错误，交由用户核对，避免误删后来建立的关系。
fn verify(data: &Value, target: u64, created: u64) -> Result<bool> {
    if !relation_status(data, target)? {
        return Ok(false);
    }
    ensure!(lottery_result::positive(&data["mid"]) == Some(target), "无法确认关注目标");
    ensure!(matches!(num(&data["attribute"]), 2 | 6)
        && data.get("special").is_none_or(|v| v == 0 || v == "0" || v == false),
        "关注类型已变化或为特别关注");
    // 服务端关系时间与本机记录允许相差至多 15 秒。这项检查无法区分窗口内的多次关注。
    let mtime = lottery_result::positive(&data["mtime"]).context("无法确认关注时间")?;
    ensure!(mtime.abs_diff(created) <= 15, "关注时间与助手记录不符");
    Ok(true)
}

/// 只取当前账号下活动结束时间和重试时间均已到达的一条记录。
/// 查询被本地取消时保留任务，其他查询错误从本轮检查时间起延后 5 分钟再查。
pub(super) async fn process_one(api: &Api, cfg: &RuntimeConfig, uid: u64, ledger: &Ledger,
                               view: &Shared, time: u64) -> Result<()> {
    if !cfg.lock().unwrap().auto_unfollow { return Ok(()); }
    let Some((target, created)) = ledger.due_follow(uid, time)? else { return Ok(()) };
    ensure!(uid > 0 && target > 0 && target != uid && created > 0, "自动取关记录身份异常");
    api.check_uid(uid)?;
    let data = match api.get(MAIN, "/x/relation", &[("fid", target.to_string())]).await {
        Ok(data) => data,
        Err(e) if e.is::<LocalCancellation>() => return Ok(()),
        Err(e) => {
            ledger.retry_follow(uid, target, time.saturating_add(300))?;
            log(view, format!("自动取关 UID {target} 查询失败，5 分钟后复查：{e:#}"));
            return Ok(());
        }
    };
    let message = match verify(&data, target, created) {
        Ok(false) => "已经没有关注，无需处理".to_owned(),
        Err(e) => format!("保留关注，请手动核对：{e:#}"),
        Ok(true) => {
            // 关系查询和提交各自排队，发送前再看一次开关，允许用户在等待期间关闭自动取关。
            let cfg = cfg.clone();
            let api = api.with_additional_write_guard(Arc::new(move || {
                ensure!(cfg.lock().unwrap().auto_unfollow, LocalCancellation("自动取关已关闭"));
                Ok(())
            }));
            let started = Arc::new(AtomicBool::new(false));
            let result = api.with_write_started(started.clone()).post(MAIN, "/x/relation/modify", &[
                ("fid", target.to_string()), ("act", "2".into()), ("re_src", "11".into()),
            ]).await;
            // 发送前取消保留原计划，其他未发送的错误从失败时起至少等五分钟再复查关系。
            // 已进入发送阶段却缺少回执时，清理任务并提示手动核对，避免自动重复提交。
            match result {
                Ok(_) => "相关抽奖已结束，已取关".to_owned(),
                Err(e) if e.is::<crate::api::FollowRejected>() => format!("取关被拒绝，请手动核对：{e:#}"),
                Err(e) if !started.load(Ordering::Relaxed) => {
                    if !e.is::<LocalCancellation>() {
                        ledger.retry_follow(uid,target,time.max(now()).saturating_add(300))?;
                        log(view,format!("自动取关 UID {target} 未能发送，5 分钟后复查：{e:#}"));
                    }
                    return Ok(());
                }
                Err(e) => format!("提交未确认，请手动核对：{e:#}"),
            }
        }
    };
    // 无需再取关、身份已变、明确拒绝及已发结果未知都会在此结案。只有上面主动返回的分支保留自动计划。
    // finish_follow 的保存错误继续向外传播，不能把本地清理失败误报为任务已经结束。
    event_log(view, LogEvent::Follow, format!("自动取关 UID {target} · {message}"));
    ledger.finish_follow(uid, target)
}
