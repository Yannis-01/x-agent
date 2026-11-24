//! 将可信工具门禁绑定到 Cordis 运行代次。

use agent_contracts::{ApprovalId, CallContext, ErrorCategory};
use agent_kernel::{ApprovalCapability, Budget, KernelTextGateway, TextToolCall, TextToolOutcome};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, marker::PhantomData, sync::Arc};

/// 工具目录提供发现，实际执行仍由注入的门禁校验授权和账本。
pub struct ToolGatewayPlugin<G>(PhantomData<fn() -> G>);

impl<G> ToolGatewayPlugin<G> {
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<G> Default for ToolGatewayPlugin<G> {
    fn default() -> Self {
        Self::new()
    }
}

impl<G: KernelTextGateway + 'static> Plugin for ToolGatewayPlugin<G> {
    type Config = G;
    type Input = Arc<G>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ToolGatewayService::<G>::NAME
    }

    fn prepare(&self, gateway: G) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(gateway))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: ApplyContext, gateway: &Arc<G>) -> Result<(), ResourceError> {
        context.provide(Arc::new(ToolGatewayService {
            gateway: gateway.clone(),
            generation: context.cancellation(),
        }))?;
        Ok(())
    }
}

/// 类型化工具端口。旧引用仍可存在，但代次退出后不能接纳新调用。
pub struct ToolGatewayService<G> {
    gateway: Arc<G>,
    generation: GenerationCancellation,
}

impl<G> Clone for ToolGatewayService<G> {
    fn clone(&self) -> Self {
        Self {
            gateway: self.gateway.clone(),
            generation: self.generation.clone(),
        }
    }
}

impl<G: KernelTextGateway + 'static> Service for ToolGatewayService<G> {
    const NAME: &'static str = "codeagent.tool.gateway";
}

impl<G> ToolGatewayService<G> {
    fn require_active(&self) -> Result<(), ErrorCategory> {
        if self.generation.is_cancelled() {
            return Err(ErrorCategory::Unavailable);
        }
        Ok(())
    }
}

impl<G: KernelTextGateway> KernelTextGateway for ToolGatewayService<G> {
    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        self.require_active()?;
        self.gateway.invoke(call, approval, context).await
    }

    async fn invoke_for_turn(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        turn_version: i64,
        budget: Budget,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        self.require_active()?;
        // 执行版本和预算必须原样交给门禁，由它登记派发意图和副作用。
        self.gateway
            .invoke_for_turn(call, approval, context, turn_version, budget)
            .await
    }

    fn approval_capability(
        &self,
        call: &TextToolCall,
        context: &CallContext,
    ) -> Option<ApprovalCapability> {
        self.require_active().ok()?;
        self.gateway.approval_capability(call, context)
    }
}
