//! 调用沙箱执行插件的适配。
use crate::orchestrator::RuntimeSource;
use std::{future::Future, pin::Pin, sync::Arc};
use sandbox_execution_contracts::{
    SandboxAssessment, SandboxDecision, SandboxProcess, SandboxRunRequest, SandboxRuntime,
    SandboxRuntimeService, SandboxStartError, SandboxUnavailable,
};

/// 通过 Cordis 服务引用调用执行插件。
pub struct CordisSandboxRuntime(SandboxRuntimeService);

impl CordisSandboxRuntime {
    /// 包装执行插件发布的服务。
    pub fn new(service: SandboxRuntimeService) -> Self {
        Self(service)
    }
}

impl RuntimeSource for CordisSandboxRuntime {
    fn assess<'a>(
        &'a self,
        request: Arc<SandboxRunRequest>,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxAssessment, SandboxUnavailable>> + Send + 'a>>
    {
        SandboxRuntime::assess(&self.0, request)
    }

    fn run<'a>(
        &'a self,
        request: Arc<SandboxRunRequest>,
        decision: SandboxDecision,
    ) -> Pin<
        Box<dyn Future<Output = Result<Box<dyn SandboxProcess>, SandboxStartError>> + Send + 'a>,
    > {
        SandboxRuntime::run(&self.0, request, decision)
    }
}