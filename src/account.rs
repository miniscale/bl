//! 界面线程按需创建并缓存账号客户端。监控与勋章使用独立的请求间隔，共享账号冷却状态。
use crate::{api::Api, model::Config, store};
use anyhow::{ensure, Result};
use std::cell::{Cell, RefCell};

// 界面侧的惰性客户端缓存；Cell/RefCell 允许界面通过共享引用调整参数，不提供跨线程同步。
pub(crate) struct Account {
    preview: bool,
    gap: Cell<u64>,
    medal_gap: Cell<u64>,
    like_gap: Cell<u64>,
    client: RefCell<Option<Api>>,
}

impl Account {
    // 只记住预览开关与请求间隔，构造时尚未读取凭据或建立网络客户端。
    pub fn new(preview: bool, config: &Config) -> Self {
        Self { preview, gap: Cell::new(config.request_gap_ms), medal_gap: Cell::new(config.medal_request_gap_ms),
            like_gap: Cell::new(config.medal_like_gap_ms), client: RefCell::new(None) }
    }

    /// 只获取已创建的客户端副本，查询本身不会触发账号文件读取。
    pub fn current(&self) -> Option<Api> {
        self.client.borrow().clone()
    }

    /// 不初始化客户端，不复制网络配置或读取磁盘。只用于本机界面的账号分区。
    pub fn cached_uid(&self) -> Option<u64> {
        self.client.borrow().as_ref().and_then(Api::local_medal_uid)
    }

    // 需要登录的操作使用此入口，将尚无已保存凭据转换为可展示的错误。
    pub fn api(&self) -> Result<Api> {
        self.saved_api()?.ok_or_else(|| anyhow::anyhow!("请先在“账号与数据”登录"))
    }

    // 预览模式直接拒绝；正常模式先用缓存，再读取已保存凭据，空凭据不创建客户端。
    pub fn saved_api(&self) -> Result<Option<Api>> {
        ensure!(!self.preview, "示例预览不连接账号或网络");
        if let Some(api) = self.current() { return Ok(Some(api)); }
        let cookie = store::load_cookie()?;
        if cookie.is_empty() { return Ok(None); }
        let expected = cookie.clone();
        let mut api = Api::new(cookie, Default::default())?
            .with_buvid3_saver(move |updated| store::save_cookie_if_current(&expected, updated));
        api.set_request_gap_ms(self.gap.get());
        api.set_medal_gap_ms(self.medal_gap.get());
        api.medal_like_gap_ms = self.like_gap.get();
        self.client.replace(Some(api.clone()));
        Ok(Some(api))
    }

    /// 先保存下次初始化所需的参数，再更新现有客户端。点赞间隔按值复制，
    /// 已拿到客户端副本的批次仍使用原来的点赞间隔。
    pub fn set_gaps(&self, config: &Config) {
        self.gap.set(config.request_gap_ms);
        self.medal_gap.set(config.medal_request_gap_ms);
        self.like_gap.set(config.medal_like_gap_ms);
        if let Some(api) = self.client.borrow_mut().as_mut() {
            api.set_request_gap_ms(config.request_gap_ms);
            api.set_medal_gap_ms(config.medal_request_gap_ms);
            api.medal_like_gap_ms = config.medal_like_gap_ms;
        }
    }

    /// 同时清空界面标签和共享快照，避免下一次刷新又显示旧账号。此处不修改磁盘文件。
    pub fn reset(&self, shared: &crate::model::Shared, label: &mut String) {
        self.client.take();
        label.clear();
        let mut view = shared.lock().unwrap();
        view.account.clear();
        view.account_generation = view.account_generation.wrapping_add(1);
        view.notifications.clear();
        view.revision += 1;
    }
}

#[cfg(test)]
mod tests {
    // 使用内存中的伪客户端核对重置效果，不读取真实账号，也不发送网络请求。
    use super::*;
    #[test]
    fn replacing_account_invalidates_client_and_both_labels() {
        let account = Account::new(true, &Config::default());
        assert!(account.api().is_err());
        account.client.replace(Some(Api::new("test".into(), Default::default()).unwrap()));
        let shared = crate::model::Shared::default();
        let mut label = String::from("old");
        shared.lock().unwrap().account = label.clone();
        account.reset(&shared, &mut label);
        assert!(account.current().is_none());
        assert!(label.is_empty());
        let view = shared.lock().unwrap();
        assert!(view.account.is_empty());
        assert_eq!(view.account_generation, 1);
        assert!(view.notifications.is_empty());
        assert_eq!(view.revision, 1);
    }
}
