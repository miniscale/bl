//! 主窗口只在手动操作或账号相关报错后核验，空闲时不发请求。
use super::*;
use crate::{
    api::Api,
    login,
    notification::{self, Kind, Target},
};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

/// 连续无法核验的次数与退避秒数；达到上限后停止自动重试，等待用户手动检查。
const MAX_VERIFY_FAILURES: u32 = 3;
const VERIFY_RETRY_DELAYS_SECS: [u64; 2] = [2, 5];

// 主窗口用 checking 接收当前核验结果，用 recheck_pending 记录仍需复核的账号相关报错。
// expired 来自共享 API 的明确失效标记；网络核验失败只影响提示和退避，不能据此宣告 Cookie 过期。
#[derive(Default)]
pub(super) struct Health {
    pub(super) expired: bool,
    pub(super) message: String,
    pub(super) checking: Option<Receiver<Result<String>>>,
    pub(super) last_result: Option<system::LoginResult>,
    recheck_pending: bool,
    verify_failures: u32,
    retry_at: Option<Instant>,
}

impl Health {
    // 仅在失效标记发生转换时返回 true，让上层只停任务和推送一次通知，不在每次定时检查中重复提示。
    fn observe(&mut self, expired: bool) -> bool {
        if self.expired == expired {
            return false;
        }
        self.expired = expired;
        self.recheck_pending = false;
        self.verify_failures = 0;
        self.retry_at = None;
        self.message = if expired {
            "Cookie 已过期或登录已失效，请重新登录"
        } else {
            "登录有效"
        }
        .into();
        true
    }

    // 核验进行中不消费 API 待办；当前轮结束后再转入重试状态。
    fn collect_pending(&mut self, api: &Api) {
        if self.checking.is_none() && api.take_login_check() {
            self.recheck_pending = true;
        }
    }

    // 手动检查重新给足重试机会；自动重试保留累计失败数，避免每轮都从第一次退避开始。
    fn begin_attempt(&mut self, manual: bool, pending: bool) {
        if manual {
            self.verify_failures = 0;
        }
        self.retry_at = None;
        if pending {
            self.recheck_pending = true;
        }
    }

    // 优先接受 API 的明确失效状态；否则区分成功、普通手动失败、仍有待办/未确认状态的失败。
    // fresh_pending 是结果到达后才收集的待办，成功也不能把这批新事件误当成本轮已经处理。
    fn finish_verify(
        &mut self,
        result: Result<String>,
        expired: bool,
        unverified: bool,
        fresh_pending: bool,
        cooldown_secs: u64,
        now: Instant,
    ) {
        if expired {
            self.recheck_pending = false;
            self.verify_failures = 0;
            self.retry_at = None;
            return;
        }
        match result {
            Ok(name) => {
                self.last_result = Some(system::LoginResult::Verified);
                // 成功只了结此前的待办；结果产生后新到的报错仍需下一轮核对。
                self.recheck_pending = fresh_pending || unverified;
                self.verify_failures = 0;
                self.retry_at = self.recheck_pending.then_some(now);
                self.message = format!("已登录 · {name}");
            }
            Err(_) => {
                self.last_result = Some(system::LoginResult::Unavailable);
                self.recheck_pending |= fresh_pending;
                if !(self.recheck_pending || unverified) {
                    self.verify_failures = 0;
                    self.retry_at = None;
                    self.message = "暂时无法核验账号，请检查网络或稍后重试".into();
                    return;
                }
                self.verify_failures = self.verify_failures.saturating_add(1);
                if self.verify_failures >= MAX_VERIFY_FAILURES {
                    self.retry_at = None;
                    self.message = if unverified {
                        "多次核验仍未确认登录状态，写操作继续暂停；请检查网络后手动检查登录状态或重新登录".into()
                    } else {
                        "多次核验账号未成功；请检查网络后手动检查登录状态或稍后重试".into()
                    };
                } else {
                    let backoff = VERIFY_RETRY_DELAYS_SECS[(self.verify_failures - 1) as usize];
                    // 共享风控冷却期间请求不会真正发出，退避至少覆盖冷却剩余时间。
                    let delay = Duration::from_secs(backoff.max(cooldown_secs.saturating_add(1)));
                    self.retry_at = Some(now + delay);
                    self.message = if unverified {
                        "登录状态尚未确认，写操作暂时暂停；稍后自动重试，也可手动检查登录状态"
                            .into()
                    } else {
                        "暂时无法核验账号，稍后自动重试，也可手动检查登录状态".into()
                    };
                }
            }
        }
    }

    // 自动核验只响应未确认状态或已排定的重试，空闲且登录正常时不周期性请求服务器。
    fn auto_check_ready(&self, unconfirmed: bool, now: Instant) -> bool {
        if self.expired || self.checking.is_some() {
            return false;
        }
        match self.retry_at {
            Some(at) => now >= at,
            None => self.verify_failures < MAX_VERIFY_FAILURES && unconfirmed,
        }
    }
}

impl LotteryApp {
    // 登录流程只在监控和勋章任务都停止后启动；成功创建流程即取消自动恢复，留给用户核对新账号。
    pub(super) fn begin_login(&mut self, method: login::Method, cx: &mut Context<Self>) {
        if self.preview || self.exiting || self.runner.is_some() || self.medal_panel.read(cx).busy()
        {
            return;
        }
        self.sign_in = None;
        match login::Login::start(method) {
            Ok(login) => {
                self.restore.cancel_auto_start();
                self.resume_at = None;
                self.sign_in = Some(login);
                self.account_scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
            Err(e) => self.report(Err(e), "", cx),
        }
    }

    // 清理待分发警告和账号目标的底部反馈；近期通知保留运行历史，不在这里删除已收集条目。
    pub(super) fn clear_login_warning(&mut self) {
        self.shared
            .lock()
            .unwrap()
            .notifications
            .retain(|n| n.kind != Kind::LoginExpired);
        if self
            .footer
            .current
            .as_ref()
            .is_some_and(|f| f.target == Some(Target::Account))
        {
            self.footer.current = None;
        }
    }

    pub(super) fn check_login(&mut self, cx: &mut Context<Self>) {
        // 用户主动检查立即开始，并重新计算连续失败次数。
        self.start_login_check(true, cx);
    }

    // 读取已保存账号后才启动后台核验；通道只交回结果，UI 状态在 tick_login 中统一更新。
    // 四十秒超时覆盖整次 verify；丢弃接收端不会强行终止已启动的网络任务，旧结果会被忽略。
    fn start_login_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.preview || self.exiting || self.health.checking.is_some() {
            return;
        }
        cx.notify();
        let api = match self.account_client.saved_api() {
            Ok(Some(api)) => api,
            Ok(None) => {
                self.health.last_result = Some(system::LoginResult::Missing);
                self.health.message = "尚未保存账号".into();
                return;
            }
            Err(_) => {
                self.health.last_result = Some(system::LoginResult::Unreadable);
                self.health.message = "无法读取账号，请检查 Windows 用户或重新登录".into();
                return;
            }
        };
        // 只有真正启动核验时才消费待办；失败或结果后新到的待办由状态机保留并重排。
        let pending = api.take_login_check();
        self.health.begin_attempt(manual, pending);
        // 换号会连同 Health 一起丢弃接收端。与监控、勋章共享限速和登录状态，使用独立的连接池。
        let (tx, rx) = std::sync::mpsc::channel();
        cx.background_executor()
            .spawn(async move {
                let result = login::run(async {
                    let probe = api.with_stop(Default::default())?;
                    tokio::time::timeout(Duration::from_secs(40), login::verify(&probe)).await?
                });
                let _ = tx.send(result);
            })
            .detach();
        self.health.checking = Some(rx);
    }

    // 窗口定时器非阻塞地推进登录：先消费共享失效转换，再收后台结果，最后按退避决定下一轮。
    // 确认失效时停止监控与勋章任务并清掉可见账号信息，不把临时网络错误当作换号或清凭据。
    pub(super) fn tick_login(&mut self, cx: &mut Context<Self>) {
        if self.preview || self.exiting {
            return;
        }
        if self.sign_in.as_mut().is_some_and(login::Login::update) {
            cx.notify();
        }
        let api = self.account_client.current();
        let expired = api.as_ref().is_some_and(|api| api.expired());
        if self.health.observe(expired) {
            if expired {
                self.resume_at = None;
                if self.runner.is_some() {
                    self.stop(cx);
                }
                if self.medal_panel.read(cx).busy() {
                    self.medal_panel.update(cx, |panel, cx| panel.stop(cx));
                }
                self.account.clear();
                let mut view = self.shared.lock().unwrap();
                view.account.clear();
                view.revision += 1;
                view.log("登录已失效，请在「账号与数据」重新登录");
                notification::enqueue(
                    &mut view,
                    &self.config,
                    Kind::LoginExpired,
                    "B 站登录已失效",
                    "请打开「账号与数据」更新 Cookie",
                );
            } else {
                self.clear_login_warning();
            }
            cx.notify();
        }
        if let Some(rx) = &self.health.checking {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("检查中断")),
            };
            self.health.checking = None;
            let now = Instant::now();
            if let Some(api) = &api {
                // 本轮成功时仍保留新到的待办。若已确认失效，finish_verify 会清空待办并停止重试。
                let fresh_pending = api.take_login_check();
                let expired = self.health.expired || api.expired();
                self.health.finish_verify(
                    result,
                    expired,
                    api.login_unverified(),
                    fresh_pending,
                    api.cooldown_seconds(),
                    now,
                );
            } else {
                self.health
                    .finish_verify(result, self.health.expired, false, false, 0, now);
            }
            cx.notify();
        }
        let Some(api) = &api else {
            return;
        };
        // 在途核验不消费待办；结果到达后再转入重试状态。
        self.health.collect_pending(api);
        let unconfirmed = self.health.recheck_pending || api.login_unverified();
        if self.health.auto_check_ready(unconfirmed, Instant::now()) {
            self.start_login_check(false, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{notification, Health, Instant, Kind, Target, MAX_VERIFY_FAILURES};
    use crate::api::Api;
    use crate::model::{Config, View};
    use std::time::Duration;

    #[test]
    fn warning_only_on_transition_and_opens_account() {
        let mut health = Health::default();
        assert!(!health.observe(false));
        assert!(health.observe(true));
        assert!(!health.observe(true));
        assert!(health.observe(false));
        assert!(health.observe(true));
        let cfg = Config {
            notifications_enabled: false,
            ..Default::default()
        };
        let mut view = View::default();
        notification::enqueue(
            &mut view,
            &cfg,
            Kind::LoginExpired,
            "登录失效",
            "请重新登录",
        );
        let notice = view.notifications.pop_front().unwrap();
        assert_eq!(notice.kind.target(), Target::Account);
        assert_eq!(notice.channel(&cfg, true), notification::Channel::InApp);
    }

    #[test]
    fn pending_during_inflight_check_is_kept_and_transient_failure_retries_then_succeeds() {
        let api = Api::new("bili_jct=mock".into(), Default::default()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut health = Health {
            checking: Some(rx),
            ..Default::default()
        };
        let now = Instant::now();
        // 核验在途时又收到登录检查请求：空闲路径不能提前消费这个待办。
        api.request_login_check();
        health.collect_pending(&api);
        assert!(!health.recheck_pending);
        // 模拟本轮结果就绪：tick 接收结果后再取本轮之后仍存在的待办。
        tx.send(Err(anyhow::anyhow!("网络超时"))).unwrap();
        let result = health.checking.take().unwrap().try_recv().unwrap();
        let fresh_pending = api.take_login_check();
        assert!(
            fresh_pending,
            "checking 期间收到的 request_login_check 不得丢失"
        );
        health.finish_verify(result, false, api.login_unverified(), fresh_pending, 0, now);
        assert_eq!(health.verify_failures, 1);
        assert!(health.recheck_pending);
        assert_eq!(health.retry_at, Some(now + Duration::from_secs(2)));
        assert!(health.message.contains("稍后自动重试") && health.message.contains("检查登录状态"));
        assert!(
            !health.message.contains("写操作暂时暂停"),
            "仅待办、未标记未确认时不应夸大写入状态"
        );
        assert!(!health.auto_check_ready(true, now + Duration::from_secs(1)));
        assert!(health.auto_check_ready(true, now + Duration::from_secs(2)));
        // 自动重排不清空待办或失败次数。
        health.begin_attempt(false, false);
        assert_eq!(health.verify_failures, 1);
        assert!(health.recheck_pending);
        assert_eq!(health.retry_at, None);
        // 后续成功清空重试与待办，不再自动复核。
        let later = now + Duration::from_secs(5);
        health.finish_verify(Ok("tester".into()), false, false, false, 0, later);
        assert_eq!(health.verify_failures, 0);
        assert!(!health.recheck_pending);
        assert_eq!(health.retry_at, None);
        assert_eq!(health.message, "已登录 · tester");
        assert!(!health.auto_check_ready(false, now + Duration::from_secs(60)));
    }

    #[test]
    fn repeated_transient_failures_back_off_until_limit_and_manual_check_resets() {
        let mut health = Health::default();
        let mut now = Instant::now();
        health.begin_attempt(false, true);
        assert!(health.recheck_pending);
        for (failures, delay) in [(1u32, 2u64), (2, 5)] {
            health.finish_verify(Err(anyhow::anyhow!("连接失败")), false, true, false, 0, now);
            assert_eq!(health.verify_failures, failures);
            assert_eq!(health.retry_at, Some(now + Duration::from_secs(delay)));
            assert!(
                health.message.contains("写操作暂时暂停")
                    && health.message.contains("稍后自动重试")
            );
            assert!(!health.auto_check_ready(true, now + Duration::from_secs(delay - 1)));
            assert!(health.auto_check_ready(true, now + Duration::from_secs(delay)));
            now += Duration::from_secs(delay);
            health.begin_attempt(false, false);
        }
        health.finish_verify(Err(anyhow::anyhow!("连接失败")), false, true, false, 0, now);
        assert_eq!(health.verify_failures, MAX_VERIFY_FAILURES);
        assert_eq!(health.retry_at, None);
        assert!(health.recheck_pending);
        assert!(
            health.message.contains("多次核验")
                && health.message.contains("写操作继续暂停")
                && health.message.contains("检查登录状态")
        );
        assert!(
            !health.auto_check_ready(true, now + Duration::from_secs(3600)),
            "达到上限后不得自动重试"
        );
        // 手动检查重新计数，使达到上限后仍可由用户恢复自动复核。
        health.begin_attempt(true, false);
        assert_eq!(health.verify_failures, 0);
        assert_eq!(health.retry_at, None);
        assert!(health.recheck_pending);
        health.finish_verify(Err(anyhow::anyhow!("仍失败")), false, true, false, 0, now);
        assert_eq!(health.verify_failures, 1);
        assert!(health.retry_at.is_some());
    }

    #[test]
    fn confirmed_expiry_is_not_retried_or_overwritten_by_transient_feedback() {
        let mut health = Health::default();
        let now = Instant::now();
        assert!(health.observe(true));
        let expired_message = health.message.clone();
        health.recheck_pending = true;
        health.finish_verify(Err(anyhow::anyhow!("网络超时")), true, true, true, 0, now);
        assert_eq!(health.message, expired_message);
        assert_eq!(health.verify_failures, 0);
        assert!(!health.recheck_pending);
        assert_eq!(health.retry_at, None);
        assert!(!health.auto_check_ready(true, now + Duration::from_secs(3600)));
    }
}
