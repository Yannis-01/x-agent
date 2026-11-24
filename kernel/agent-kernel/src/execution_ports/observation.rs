//! 内核调用只读 Provider 前后，由应用记录持久账本。

use super::KernelModelRequest;
use crate::TextBudgetSnapshot;
use agent_contracts::{CallContext, ErrorCategory};
use std::{borrow::Cow, future::Future, pin::Pin};

/// 可信宿主装配的 Provider 实现版本与非凭据配置摘要。
#[derive(Clone)]
pub struct TextProviderIdentity {
    pub plugin_id: Cow<'static, str>,
    pub plugin_version: Cow<'static, str>,
    pub config_digest: [u8; 32],
}

pub type ObservationFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), ErrorCategory>> + Send + 'a>>;

/// 应用实现观测端口。开始事实提交成功后才派发，取消或超时也会尝试记录结果。
pub trait ModelCallObserver: Send + Sync {
    fn started<'a>(
        &'a self,
        call: &'a CallContext,
        turn_version: i64,
        budget: TextBudgetSnapshot,
        request: &'a KernelModelRequest<'_>,
    ) -> ObservationFuture<'a>;

    fn finished<'a>(
        &'a self,
        call: &'a CallContext,
        turn_version: i64,
        step: u32,
        result: Result<(), ErrorCategory>,
        settled_budget: Option<TextBudgetSnapshot>,
    ) -> ObservationFuture<'a>;
}
