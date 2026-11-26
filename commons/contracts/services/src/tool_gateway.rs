//! 工具调用的公共服务槽，不携带门禁实现类型。
use agent_contracts::{
    ApprovalCapability, ApprovalId, Budget, CallContext, ErrorCategory, KernelTextGateway,
    TextToolCall, TextToolOutcome,
};
use std::{future::Future, pin::Pin, sync::Arc};

pub type ToolFuture<'a> =
    Pin<Box<dyn Future<Output = Result<TextToolOutcome, ErrorCategory>> + Send + 'a>>;
pub trait ToolGatewayBackend: Send + Sync + 'static {
    fn invoke<'a>(
        &'a self,
        call: &'a TextToolCall,
        approval: Option<&'a ApprovalId>,
        context: CallContext,
    ) -> ToolFuture<'a>;
    fn invoke_for_turn<'a>(
        &'a self,
        call: &'a TextToolCall,
        approval: Option<&'a ApprovalId>,
        context: CallContext,
        turn_version: i64,
        budget: Budget,
    ) -> ToolFuture<'a>;
    fn approval_capability(
        &self,
        call: &TextToolCall,
        context: &CallContext,
    ) -> Option<ApprovalCapability>;
}
#[derive(Clone)]
pub struct ToolGatewayService(Arc<dyn ToolGatewayBackend>);
impl ToolGatewayService {
    pub fn new(backend: impl ToolGatewayBackend) -> Self {
        Self(Arc::new(backend))
    }
}
impl cordis_kernel::Service for ToolGatewayService {
    const NAME: &'static str = "codeagent.tool.gateway";
}
impl KernelTextGateway for ToolGatewayService {
    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        self.0.invoke(call, approval, context).await
    }
    async fn invoke_for_turn(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        turn_version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        self.0
            .invoke_for_turn(call, approval, context, turn_version, budget)
            .await
    }
    fn approval_capability(
        &self,
        call: &TextToolCall,
        context: &CallContext,
    ) -> Option<ApprovalCapability> {
        self.0.approval_capability(call, context)
    }
}
