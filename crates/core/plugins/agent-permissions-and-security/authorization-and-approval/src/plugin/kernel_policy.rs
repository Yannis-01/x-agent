//! Cordis generation adapter publishing agent_kernel.policy_service.v1.
//!
//! The restricted ExecutionGrantMirrorWriter is granted by the RunStore provider
//! at assembly (passed in the assembly input, not published as a general service).
//! After retirement the old handle rejects new calls with NotReady.

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{
    AgentKernelPolicyService, PolicyDecision, PolicyDecisionRequest, PolicyService, ResolveApproval,
};
use core_contracts::agent_kernel::{ApprovalResolution, KernelError, KernelErrorCode};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use futures_util::future::BoxFuture;

use crate::kernel_policy::{KernelPolicyAdapter, KernelPolicyAssembly};

struct ManagedKernelPolicy {
    adapter: KernelPolicyAdapter,
    cancellation: GenerationCancellation,
}

impl ManagedKernelPolicy {
    fn active(&self) -> Result<(), KernelError> {
        if self.cancellation.is_cancelled() {
            return Err(KernelError::new(
                KernelErrorCode::NotReady,
                "policy service generation is closed",
            ));
        }
        Ok(())
    }
}

impl PolicyService for ManagedKernelPolicy {
    fn decide<'a>(
        &'a self,
        request: PolicyDecisionRequest,
    ) -> BoxFuture<'a, Result<PolicyDecision, KernelError>> {
        Box::pin(async move {
            self.active()?;
            self.adapter.decide(request).await
        })
    }

    fn resolve<'a>(
        &'a self,
        request: ResolveApproval,
    ) -> BoxFuture<'a, Result<ApprovalResolution, KernelError>> {
        Box::pin(async move {
            self.active()?;
            self.adapter.resolve(request).await
        })
    }
}

/// Mounts the AgentKernel v1 PolicyService adapter into a Cordis generation.
pub struct KernelPolicyPlugin;

impl Plugin for KernelPolicyPlugin {
    type Config = KernelPolicyAssembly;
    type Input = KernelPolicyAssembly;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        AgentKernelPolicyService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let adapter = KernelPolicyAdapter::new(input.clone());
        // 把「调用编号 → 工具名称」的查询句柄登记到共享位置：内核事件出口发布
        // 审批请求时据此写明是哪个工具在请求执行。
        crate::kernel_policy::set_approval_tool_names(adapter.approval_tool_names());
        let managed = ManagedKernelPolicy {
            adapter,
            cancellation: context.cancellation(),
        };
        context
            .provide(Arc::new(AgentKernelPolicyService {
                api: Box::new(managed),
            }))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}
