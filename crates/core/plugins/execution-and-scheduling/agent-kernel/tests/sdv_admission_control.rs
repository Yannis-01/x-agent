//! Admission retries must validate semantics and schedule each admitted lease once.
#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::agent_kernel::{LoopFactory, ResumeRunRequest, StartRunRequest};
use codeagent_plugin_agent_kernel::{
    AgentKernel, KernelPorts, MemoryRunStore, r#loop::LoopSpawner,
};
use core_contracts::{
    TurnId,
    agent_kernel::{KernelError, KernelErrorCode, OperationId},
};
use futures_util::future::BoxFuture;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use support::{
    binding,
    mocks::{MockModelPort, MockPolicyService, MockToolPort, PolicyScript},
};

struct CountScheduled(Arc<AtomicUsize>);
impl LoopSpawner for CountScheduled {
    fn spawn(&self, _future: BoxFuture<'static, ()>) -> Result<(), KernelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn kernel() -> (Arc<AgentKernel>, Arc<AtomicUsize>) {
    let store = Arc::new(MemoryRunStore::new());
    let scheduled = Arc::new(AtomicUsize::new(0));
    let kernel = AgentKernel::new(KernelPorts {
        model: Arc::new(MockModelPort::new(Vec::new())),
        tools: Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest)),
        policy: Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow)),
        store,
        assembler: None,
        events: None,
        spawner: Some(Arc::new(CountScheduled(scheduled.clone()))),
        hooks: None,
        host_context: None,
        host_contexts: None,
    });
    (kernel, scheduled)
}

fn start() -> StartRunRequest {
    StartRunRequest {
        schema_version: 1,
        operation_id: OperationId::new("admit-once"),
        turn_id: TurnId::new("turn-once"),
        input: "original".into(),
        binding: binding(),
    }
}

/// SDV for semantic admission conflicts while the original writer is still registered.
/// # Brief
/// Same-key retries return the original receipt, but changed input or binding must conflict.
// covers: AK-F-002
#[tokio::test]
async fn sdv_registered_admission_still_validates_request_digest() {
    let (kernel, scheduled) = kernel();
    let first = kernel.start(start()).await.unwrap();
    assert_eq!(kernel.start(start()).await.unwrap(), first);
    let mut changed = start();
    changed.input = "different".into();
    assert_eq!(
        kernel.start(changed).await.unwrap_err().code,
        KernelErrorCode::IdempotencyConflict
    );
    let mut changed = start();
    changed.binding.policy_generation = 2;
    assert_eq!(
        kernel.start(changed).await.unwrap_err().code,
        KernelErrorCode::IdempotencyConflict
    );
    assert_eq!(scheduled.load(Ordering::SeqCst), 1);
}

/// SDV for idempotent resume scheduling.
/// # Brief
/// Retrying one takeover operation must not reset its active flag or spawn a second driver.
// covers: AK-F-002, AK-F-013
#[tokio::test]
async fn sdv_replayed_resume_does_not_schedule_the_same_fence_twice() {
    let (kernel, scheduled) = kernel();
    let first = kernel.start(start()).await.unwrap();
    let resume = ResumeRunRequest {
        schema_version: 1,
        operation_id: OperationId::new("resume-once"),
        run_id: first.run_id,
        expected_revision: first.accepted_revision,
    };
    let resumed = kernel.resume(resume.clone()).await.unwrap();
    assert_eq!(kernel.resume(resume).await.unwrap(), resumed);
    assert_eq!(scheduled.load(Ordering::SeqCst), 2);
}
