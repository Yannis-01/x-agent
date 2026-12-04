//! 将可信工具门禁绑定到 Cordis 运行代次。

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::{ApprovalCapability, Budget, KernelTextGateway, TextToolCall};
use core_contracts::{ApprovalId, CallContext, ErrorCategory};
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
        ToolGatewayService::NAME
    }

    fn prepare(&self, gateway: G) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(gateway))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        gateway: &Arc<G>,
    ) -> Result<(), ResourceError> {
        context.provide(Arc::new(ToolGatewayService::new(ManagedGateway {
            gateway: gateway.clone(),
            generation: context.cancellation(),
        })))?;
        Ok(())
    }
}

pub use tool_execution_contracts::services::ToolGatewayService;
use tool_execution_contracts::services::{ToolFuture, ToolGatewayBackend};
struct ManagedGateway<G> {
    gateway: Arc<G>,
    generation: GenerationCancellation,
}
impl<G> ManagedGateway<G> {
    fn require_active(&self) -> Result<(), ErrorCategory> {
        if self.generation.is_cancelled() {
            Err(ErrorCategory::Unavailable)
        } else {
            Ok(())
        }
    }
}
impl<G: KernelTextGateway + 'static> ToolGatewayBackend for ManagedGateway<G> {
    fn invoke<'a>(
        &'a self,
        call: &'a TextToolCall,
        approval: Option<&'a ApprovalId>,
        context: CallContext,
    ) -> ToolFuture<'a> {
        Box::pin(async move {
            self.require_active()?;
            self.gateway.invoke(call, approval, context).await
        })
    }
    fn invoke_for_turn<'a>(
        &'a self,
        call: &'a TextToolCall,
        approval: Option<&'a ApprovalId>,
        context: CallContext,
        turn_version: i64,
        budget: Budget,
    ) -> ToolFuture<'a> {
        Box::pin(async move {
            self.require_active()?;
            self.gateway
                .invoke_for_turn(call, approval, context, turn_version, budget)
                .await
        })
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
