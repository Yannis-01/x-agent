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

/// Binds model routing and the remaining turn budget to a single model step.
pub trait TurnModelRuntime: Sync {
    /// Supplies the inference handle for this model step. `request` carries the remaining Turn
    /// budget, and `context` supplies the authenticated scope, deadline and cancellation.
    /// The handle prepares one dispatch against the Turn's admitted provider binding.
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
