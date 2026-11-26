//! 执行循环使用公共能力端口。空工具实现仍归执行插件所有。

pub use agent_contracts::{
    ApprovalCapability, ApprovalRisk, KernelMessage, KernelModelProvider, KernelModelRequest,
    KernelTextGateway, ModelAction, ModelFailure, ModelReply, TextOperation, TextToolCall,
    TextToolFeedback, TextToolOutcome,
};
use agent_contracts::{ApprovalId, CallContext, ErrorCategory};
mod observation;
pub use observation::{ModelCallObserver, ObservationFuture, TextProviderIdentity};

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
