//! Admission retries must validate semantics and schedule each admitted lease once.
#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::agent_kernel::{
    HistoryQuery, LoopFactory, ResumeRunRequest, RunStore, StartRunRequest,
};
use codeagent_plugin_agent_kernel::{
    AgentKernel, KernelPorts, MemoryRunStore, SqliteRunStore, r#loop::LoopSpawner,
};
use core_contracts::{
    TurnId,
    agent_kernel::{
        ConfirmedInputRef, ConversationRevision, DurableFact, ExecutionGrantMirrorWriter,
        KernelError, KernelErrorCode, OperationId,
    },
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

fn kernel_with_store<S>(store: Arc<S>) -> (Arc<AgentKernel>, Arc<AtomicUsize>)
where
    S: RunStore + ExecutionGrantMirrorWriter + 'static,
{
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

fn kernel() -> (Arc<AgentKernel>, Arc<AtomicUsize>) {
    kernel_with_store(Arc::new(MemoryRunStore::new()))
}

fn start() -> StartRunRequest {
    StartRunRequest {
        confirmed_input: None,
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

/// SDV for the confirmed input revision across a real RunStore reopen.
/// # Brief
/// A durable input reference survives restart, and a reused key cannot change that reference.
#[tokio::test]
async fn sdv_confirmed_input_survives_reopen_and_conflicts_on_revision_change() {
    let db = support::temp_db();
    let path = db.path();
    let mut request = start();
    let confirmed = ConfirmedInputRef {
        conversation_id: "conversation-1".into(),
        input_id: "input-1".into(),
        operation_id: request.operation_id.clone(),
        revision: ConversationRevision(12),
    };
    request.confirmed_input = Some(confirmed.clone());
    let first = {
        let store = Arc::new(SqliteRunStore::open(&path).unwrap());
        let (kernel, scheduled) = kernel_with_store(store);
        let first = kernel.start(request.clone()).await.unwrap();
        assert_eq!(kernel.start(request.clone()).await.unwrap(), first);
        assert_eq!(scheduled.load(Ordering::SeqCst), 1);
        first
    };
    let store = Arc::new(SqliteRunStore::open(path).unwrap());
    let history = store
        .history(HistoryQuery {
            turn_id: first.turn_id.clone(),
            run_id: Some(first.run_id.clone()),
            after_commit_seq: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(history.facts.len(), 1);
    assert!(matches!(
        &history.facts[0].fact,
        DurableFact::RunAdmitted { confirmed_input: Some(input), .. } if input == &confirmed
    ));

    let (kernel, scheduled) = kernel_with_store(store);
    assert_eq!(kernel.start(request.clone()).await.unwrap(), first);
    request.confirmed_input.as_mut().unwrap().revision = ConversationRevision(13);
    assert_eq!(
        kernel.start(request.clone()).await.unwrap_err().code,
        KernelErrorCode::IdempotencyConflict
    );
    request.confirmed_input.as_mut().unwrap().operation_id = "another-operation".into();
    assert_eq!(
        kernel.start(request).await.unwrap_err().code,
        KernelErrorCode::InvalidInput
    );
    assert_eq!(scheduled.load(Ordering::SeqCst), 0);
}

/// SDV for idempotent resume scheduling.
/// # Brief
/// Retrying one takeover operation must not reset its active flag or spawn a second driver.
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
