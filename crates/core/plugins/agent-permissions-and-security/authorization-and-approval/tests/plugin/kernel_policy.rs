//! The adapter publishes agent_kernel.policy_service.v1; the restricted writer is
//! granted at assembly, and a retired generation rejects new calls with NotReady.

#[path = "../support/kernel_policy.rs"]
mod support;

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{AgentKernelPolicyService, PolicyDecision};
use codeagent_plugin_authorization_and_approval::gateway::RiskLevel;
use codeagent_plugin_authorization_and_approval::kernel_policy::{
    KernelPolicyAssembly, KernelPolicyPlugin, MemoryApprovalLedger,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::agent_kernel::KernelErrorCode;
use support::*;

#[tokio::test]
async fn publishes_policy_service_and_retirement_closes_the_old_handle() {
    let store = Arc::new(MemoryRunStore::new());
    let _lease = prepared(store.as_ref()).await;
    let writer: Arc<dyn ExecutionGrantMirrorWriter> = store.clone();
    let assembly = KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway: gateway(),
        ledger: Arc::new(MemoryApprovalLedger::new()),
        writer,
        tools: tools_map(RiskLevel::Low),

        legacy_permission_tools: std::collections::BTreeSet::new(),
        tool_verdict: None,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(KernelPolicyPlugin, assembly).unwrap())
        .await
        .unwrap();
    let service = ctx.get::<AgentKernelPolicyService>().unwrap();
    let decision = service
        .call_async(|svc, _| async move {
            svc.api
                .decide(decision_request("turn-1", "run-1", "call-1"))
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(decision, PolicyDecision::Allow(_)));

    // Retirement protection: the old handle must reject new calls.
    let old = service.trace(ctx.clone()).original().clone();
    fiber.dispose().await.unwrap();
    let error = old
        .api
        .decide(decision_request("turn-1", "run-1", "call-1"))
        .await
        .unwrap_err();
    assert_eq!(error.code, KernelErrorCode::NotReady);
}
