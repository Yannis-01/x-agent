//! Cordis ServiceRef → 对象安全端口的转发适配。
//!
//! 端口签名不泄漏 Cordis 类型：适配器把每次业务调用经 `ServiceRef::call_async`
//! 转发到提供方代次，保护提供方资源；提供方退役后旧句柄调用返回 NotReady。

use std::sync::Arc;

use crate::AgentKernelEventSinkService;
use agent_runtime_contracts::agent_kernel::{
    AdmitRun, AgentKernelContextAssemblerService, AgentKernelModelPortService,
    AgentKernelPolicyService, AgentKernelRunStoreService, AgentKernelToolPortService,
    AssembleRequest, AssembledContext, BeforeSendObserver, ContextAssembler, DurableEvent,
    EphemeralDelta, EventPublishReceipt, EventSink, ExecuteToolCall, HistoryPage, HistoryQuery,
    LoadRun, ModelCapabilities, ModelCapabilityQuery, ModelPort, PolicyDecision,
    PolicyDecisionRequest, PolicyService, PrepareModelCall, PrepareToolCall, PreparedModelCall,
    PreparedToolCall, PublishBatch, PublishScan, ReceiptQueryResult, RecoveryBatch, RecoveryScan,
    ResolveApproval, ResumeRun, RunLease, RunSnapshot, RunStore, ToolCatalogQuery,
    ToolCatalogSnapshot, ToolExecutionReport, ToolPort, ToolReceiptQuery,
};
use cordis_plugin_sdk::ServiceRef;
use core_contracts::agent_kernel::{
    ApprovalResolution, BarrierReceipt, BarrierRequest, CommitFacts, CommitReceipt,
    ExecutionPermit, KernelError, KernelErrorCode, OpenExecutionGate,
};
use futures_util::future::BoxFuture;

pub(crate) struct EventSinkRef(pub ServiceRef<AgentKernelEventSinkService>);

impl EventSink for EventSinkRef {
    fn ephemeral<'a>(&'a self, delta: EphemeralDelta) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.ephemeral(delta).await })
                .await
                .map_err(|_| not_ready("event sink"))?
        })
    }

    fn publish_durable<'a>(
        &'a self,
        event: DurableEvent,
    ) -> BoxFuture<'a, Result<EventPublishReceipt, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.publish_durable(event).await })
                .await
                .map_err(|_| not_ready("event sink"))?
        })
    }

    fn audit_before_send<'a>(
        &'a self,
        record: agent_runtime_contracts::agent_kernel::RequestAuditRecord,
    ) -> BoxFuture<
        'a,
        Result<agent_runtime_contracts::agent_kernel::ObservationAccepted, KernelError>,
    > {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.audit_before_send(record).await })
                .await
                .map_err(|_| not_ready("event sink"))?
        })
    }
}

fn not_ready(port: &str) -> KernelError {
    KernelError::new(
        KernelErrorCode::NotReady,
        format!("{port} provider is unavailable"),
    )
}

/// 模型端口转发。
pub(crate) struct ModelPortRef(pub ServiceRef<AgentKernelModelPortService>);

impl ModelPort for ModelPortRef {
    fn capabilities<'a>(
        &'a self,
        query: ModelCapabilityQuery,
    ) -> BoxFuture<'a, Result<ModelCapabilities, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.capabilities(query).await })
                .await
                .map_err(|_| not_ready("model port"))?
        })
    }
    fn prepare<'a>(
        &'a self,
        request: PrepareModelCall,
        observer: Arc<dyn BeforeSendObserver>,
    ) -> BoxFuture<'a, Result<Arc<dyn PreparedModelCall>, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.prepare(request, observer).await })
                .await
                .map_err(|_| not_ready("model port"))?
        })
    }
}

/// 工具端口转发。
pub(crate) struct ToolPortRef(pub ServiceRef<AgentKernelToolPortService>);

impl ToolPort for ToolPortRef {
    fn catalog<'a>(
        &'a self,
        query: ToolCatalogQuery,
    ) -> BoxFuture<'a, Result<ToolCatalogSnapshot, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.catalog(query).await })
                .await
                .map_err(|_| not_ready("tool port"))?
        })
    }
    fn prepare_and_gate<'a>(
        &'a self,
        request: PrepareToolCall,
    ) -> BoxFuture<'a, Result<PreparedToolCall, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.prepare_and_gate(request).await })
                .await
                .map_err(|_| not_ready("tool port"))?
        })
    }
    fn commit_and_execute<'a>(
        &'a self,
        request: ExecuteToolCall,
    ) -> BoxFuture<'a, Result<ToolExecutionReport, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.commit_and_execute(request).await })
                .await
                .map_err(|_| not_ready("tool port"))?
        })
    }
    fn query_receipt<'a>(
        &'a self,
        query: ToolReceiptQuery,
    ) -> BoxFuture<'a, Result<ReceiptQueryResult, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.query_receipt(query).await })
                .await
                .map_err(|_| not_ready("tool port"))?
        })
    }
}

/// 事实存储端口转发。
pub(crate) struct RunStoreRef(pub ServiceRef<AgentKernelRunStoreService>);

impl RunStore for RunStoreRef {
    fn admit<'a>(&'a self, request: AdmitRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.admit(request).await })
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
    fn resume<'a>(&'a self, request: ResumeRun) -> BoxFuture<'a, Result<RunLease, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.resume(request).await })
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
    fn load<'a>(&'a self, request: LoadRun) -> BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.load(request).await })
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
    fn history<'a>(
        &'a self,
        query: HistoryQuery,
    ) -> BoxFuture<'a, Result<HistoryPage, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.history(query).await })
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
    fn commit<'a>(
        &'a self,
        request: CommitFacts,
    ) -> BoxFuture<'a, Result<CommitReceipt, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.commit(request).await })
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
    fn open_execution_gate<'a>(
        &'a self,
        request: OpenExecutionGate,
    ) -> BoxFuture<'a, Result<ExecutionPermit, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.open_execution_gate(request).await })
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
    fn assert_pre_send_barrier<'a>(
        &'a self,
        request: BarrierRequest,
    ) -> BoxFuture<'a, Result<BarrierReceipt, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(
                    |lease, _| async move { lease.api.assert_pre_send_barrier(request).await },
                )
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
    fn scan_recovery<'a>(
        &'a self,
        request: RecoveryScan,
    ) -> BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.scan_recovery(request).await })
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
    fn scan_publishable<'a>(
        &'a self,
        request: PublishScan,
    ) -> BoxFuture<'a, Result<PublishBatch, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.scan_publishable(request).await })
                .await
                .map_err(|_| not_ready("run store"))?
        })
    }
}

/// 权限端口转发。
pub(crate) struct PolicyServiceRef(pub ServiceRef<AgentKernelPolicyService>);

impl PolicyService for PolicyServiceRef {
    fn decide<'a>(
        &'a self,
        request: PolicyDecisionRequest,
    ) -> BoxFuture<'a, Result<PolicyDecision, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.decide(request).await })
                .await
                .map_err(|_| not_ready("policy service"))?
        })
    }
    fn resolve<'a>(
        &'a self,
        request: ResolveApproval,
    ) -> BoxFuture<'a, Result<ApprovalResolution, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.resolve(request).await })
                .await
                .map_err(|_| not_ready("policy service"))?
        })
    }
}

/// 可选装配器转发。
pub(crate) struct ContextAssemblerRef(pub ServiceRef<AgentKernelContextAssemblerService>);

impl ContextAssembler for ContextAssemblerRef {
    fn assemble<'a>(
        &'a self,
        request: AssembleRequest,
    ) -> BoxFuture<'a, Result<AssembledContext, KernelError>> {
        Box::pin(async move {
            self.0
                .call_async(|lease, _| async move { lease.api.assemble(request).await })
                .await
                .map_err(|_| not_ready("context assembler"))?
        })
    }
}
