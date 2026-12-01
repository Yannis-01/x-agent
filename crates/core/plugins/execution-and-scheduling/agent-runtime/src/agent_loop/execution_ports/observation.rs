//! 内核调用只读 Provider 前后，由应用记录持久账本。

use super::KernelModelRequest;
use crate::codeagent_plugin_agent_runtime::agent_loop::TextBudgetSnapshot;
use core_contracts::{CallContext, ErrorCategory};
use std::{future::Future, pin::Pin};

pub use core_contracts::TextProviderIdentity;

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
