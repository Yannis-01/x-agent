//! 执行循环使用公共能力端口。空工具实现仍归执行插件所有。

pub use core_contracts::{
    ApprovalCapability, ApprovalRisk, KernelMessage, KernelModelProvider, KernelModelRequest,
    KernelTextGateway, ModelAction, ModelFailure, ModelReply, TextOperation, TextToolCall,
    TextToolFeedback, TextToolOutcome,
};
use core_contracts::{ApprovalId, CallContext, ErrorCategory};
use model_access_contracts::inference::LlmRuntimeApi;
mod observation;
pub use observation::{ModelCallObserver, ObservationFuture, TextProviderIdentity};

/// 将本轮模型路由和剩余预算绑定到一次模型调用。
pub trait TurnModelRuntime: Sync {
    /// 返回本次模型调用的推理句柄。`request` 携带本轮剩余预算，`context` 携带已授权的
    /// 调用作用域、截止时间和取消令牌。句柄沿用本轮接纳时确认的接入来准备出站调用。
    fn bind(
        &self,
        request: &KernelModelRequest<'_>,
        context: CallContext,
    ) -> Box<dyn LlmRuntimeApi + '_>;
}

/// 纯文本内核的空工具端口，任何模型发出的工具请求都返回拒绝。
pub struct EmptyToolGateway;

impl KernelTextGateway for EmptyToolGateway {
    async fn invoke(
        &self,
        _: &TextToolCall,
        _: Option<&ApprovalId>,
        _: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        Ok(TextToolOutcome::Denied)
    }
}
