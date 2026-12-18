//! Shared builders for the ToolPort sdv suites: adapter assembly over the
//! existing Tool Runtime fixture, kernel DTO constructors, and PR-4 RunStore /
//! PR-2 PolicyService integration helpers. Digests reuse the agent-kernel digest
//! module so prepared-call facts, grants and gates bind identically.
#![allow(dead_code, unused_imports)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_runtime_contracts::agent_kernel::{
    ExecuteToolCall, IdempotencyCapability, PrepareToolCall, PreparedToolCall, ReceiptCapability,
    ToolCatalogQuery, ToolDefinitionView, ToolExecutionMode, ToolReceiptQuery,
};
use codeagent_plugin_agent_kernel::digest;
pub use codeagent_plugin_agent_kernel::{MemoryRunStore, SqliteRunStore};
use codeagent_plugin_tool_runtime::kernel_tool_port::{
    FrozenCatalog, KernelToolPort, SqliteReceiptStore, ToolContextFactory, ToolHookAudit,
    ToolHookClassification,
};
use core_contracts::agent_kernel::{
    CallId, Digest, DigestAlgorithm, ExecutionPermit, FencingToken, KernelError, KernelErrorCode,
    OperationId, PermitId, Revision, RunBinding, RunId, RunLimits, SubjectRef, Timestamp,
};
use core_contracts::{CallContext, ModelRef, TurnId};
use serde_json::{Value, json};
use tool_execution_contracts::ToolCallContext;

use crate::runtime::{Fixture, name};

pub fn ts() -> Timestamp {
    Timestamp("2026-01-01T00:00:00.000Z".to_string())
}

pub fn test_digest(label: &str) -> Digest {
    Digest::new(
        DigestAlgorithm::Sha256,
        digest::sha256_hex(label.as_bytes()),
    )
    .unwrap()
}

/// One fixed catalog entry for a registered test tool.
pub fn view(tool_name: &str, input_schema: Value) -> ToolDefinitionView {
    ToolDefinitionView {
        tool_name: tool_name.to_string(),
        description: "test tool".to_string(),
        input_schema,
        execution_mode: ToolExecutionMode::Exclusive,
        idempotency: Some(IdempotencyCapability {
            key_required: false,
        }),
        receipt_query: Some(ReceiptCapability { queryable: true }),
    }
}

pub fn object_schema() -> Value {
    json!({"type":"object"})
}

pub fn catalog(tools: Vec<ToolDefinitionView>) -> FrozenCatalog {
    FrozenCatalog::new(tools).unwrap()
}

pub fn audit_pure(names: &[&str]) -> ToolHookAudit {
    let mut audit = ToolHookAudit::new();
    for tool in names {
        audit = audit.classify(name(tool), ToolHookClassification::pure());
    }
    audit
}

/// Trusted runtime call-context factory bound to the fixture's access policy.
pub fn context_factory(fixture: &Fixture) -> ToolContextFactory {
    let access = fixture.policy();
    Arc::new(move |_request| {
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(5),
            "subject".into(),
        );
        request.session_id = Some("session".into());
        ToolCallContext::new(request, access.clone())
            .map_err(|_| KernelError::new(KernelErrorCode::InvalidInput, "context mismatch"))
    })
}

/// Assembles the adapter over a runtime fixture with a trusted context factory.
pub fn assemble(
    fixture: &Fixture,
    hook_audit: ToolHookAudit,
    catalog: FrozenCatalog,
    receipts: Arc<SqliteReceiptStore>,
) -> KernelToolPort {
    KernelToolPort::new(
        fixture.service.clone(),
        context_factory(fixture),
        hook_audit,
        receipts,
        catalog,
        tokio::runtime::Handle::current(),
    )
}

pub fn prepare_request(
    turn: &str,
    run: &str,
    call: &str,
    tool_name: &str,
    arguments: Value,
    catalog_digest: Digest,
) -> PrepareToolCall {
    PrepareToolCall {
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        call_id: CallId::new(call),
        tool_name: tool_name.to_string(),
        arguments,
        tool_catalog_digest: catalog_digest,
    }
}

/// A permit consistent with the frozen preparation, as the RunStore gate would
/// mint it. Unit suites use this directly; the integration suite obtains a real
/// permit from SqliteRunStore.open_execution_gate.
pub fn mint_permit(prepared: &PreparedToolCall, permit_id: &str) -> ExecutionPermit {
    ExecutionPermit {
        schema_version: 1,
        permit_id: PermitId::new(permit_id),
        grant_id: core_contracts::agent_kernel::GrantId::new(format!("grant-{permit_id}")),
        subject_digest: test_digest("subject"),
        run_id: prepared.run_id.clone(),
        turn_id: prepared.turn_id.clone(),
        call_id: prepared.call_id.clone(),
        fencing_token: FencingToken(1),
        gate_revision: Revision(2),
        gate_commit_seq: core_contracts::agent_kernel::CommitSeq(3),
        args_digest: prepared.args_digest.clone(),
        tool_binding_digest: prepared.tool_binding_digest.clone(),
        permission_boundary_digest: test_digest("boundary"),
        gate_operation_id: OperationId::new(format!("gate-{permit_id}")),
    }
}

pub fn execute_request(prepared: PreparedToolCall, permit: ExecutionPermit) -> ExecuteToolCall {
    ExecuteToolCall {
        prepared,
        permit,
        idempotency_key: None,
        cancellation: core_contracts::CancellationToken::new(),
    }
}

pub fn receipt_query(call: &str, permit_id: &str) -> ToolReceiptQuery {
    ToolReceiptQuery {
        call_id: CallId::new(call),
        permit_id: PermitId::new(permit_id),
        idempotency_key: None,
    }
}

// ---- PR-4 RunStore / PR-2 PolicyService integration builders ----

pub fn binding(catalog_digest: Digest) -> RunBinding {
    RunBinding {
        schema_version: 1,
        subject: SubjectRef {
            subject_kind: "user".to_string(),
            subject_id: "subject-1".into(),
        },
        subject_digest: test_digest("subject"),
        model: core_contracts::agent_kernel::ModelBinding {
            logical: ModelRef {
                provider_id: None,
                model_id: "model-a".to_string(),
            },
            resolved: ModelRef {
                provider_id: None,
                model_id: "model-a".to_string(),
            },
        },
        tool_catalog_digest: catalog_digest,
        policy_generation: 1,
        policy_digest: test_digest("policy"),
        permission_boundary_digest: test_digest("boundary"),
        config_snapshot_digest: test_digest("config"),
        limits: RunLimits {
            max_turns: Some(8),
            max_total_tokens: Some(100_000),
            total_time_ms: Some(60_000),
        },
    }
}

pub fn binding_digest(catalog_digest: Digest) -> Digest {
    digest::run_binding_digest(&binding(catalog_digest)).unwrap()
}

pub async fn admit<S: agent_runtime_contracts::agent_kernel::RunStore>(
    store: &S,
    turn: &str,
    run: &str,
    catalog_digest: Digest,
) -> agent_runtime_contracts::agent_kernel::RunLease {
    let request = agent_runtime_contracts::agent_kernel::AdmitRun {
        confirmed_input: None,
        schema_version: 1,
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        operation_id: OperationId::new("op-admit"),
        expected_revision: None,
        binding: binding(catalog_digest),
        input: "hello".to_string(),
        request_digest: test_digest(&format!("admit:{turn}:{run}")),
        initial_facts: Vec::new(),
    };
    store.admit(request).await.unwrap()
}

pub fn call_prepared_fact(
    prepared: &PreparedToolCall,
) -> core_contracts::agent_kernel::DurableFact {
    core_contracts::agent_kernel::DurableFact::CallPrepared {
        call_id: prepared.call_id.clone(),
        tool_name: prepared.tool_name.clone(),
        final_args: prepared.final_args.clone(),
        args_digest: prepared.args_digest.clone(),
        tool_binding_digest: prepared.tool_binding_digest.clone(),
    }
}

pub fn reply_fact(prepared: &PreparedToolCall) -> core_contracts::agent_kernel::DurableFact {
    core_contracts::agent_kernel::DurableFact::ModelResponseCommitted {
        model_request_id: "mreq-1".to_string(),
        attempt_id: core_contracts::agent_kernel::AttemptId::new("attempt-1"),
        content: vec![core_contracts::agent_kernel::ModelBlock::Text(
            "ok".to_string(),
        )],
        calls: vec![prepared.call_id.clone()],
        tool_calls: vec![core_contracts::agent_kernel::ToolCallIntent {
            call_id: prepared.call_id.clone(),
            tool_name: prepared.tool_name.clone(),
            arguments: prepared.final_args.clone(),
        }],
        usage: core_contracts::agent_kernel::UsageSnapshot {
            input_tokens: 10,
            output_tokens: 5,
            total_tokens: 15,
        },
    }
}

pub fn new_fact(
    fact_id: &str,
    payload: core_contracts::agent_kernel::DurableFact,
) -> core_contracts::agent_kernel::NewFact {
    core_contracts::agent_kernel::NewFact {
        fact_id: core_contracts::agent_kernel::FactId::new(fact_id),
        kind: payload.kind(),
        payload_digest: digest::fact_payload_digest(&payload).unwrap(),
        payload,
        occurred_at: ts(),
    }
}

pub fn commit_request(
    turn: &str,
    run: &str,
    op: &str,
    fence: u64,
    expected_revision: u64,
    catalog_digest: Digest,
    facts: Vec<core_contracts::agent_kernel::NewFact>,
) -> core_contracts::agent_kernel::CommitFacts {
    core_contracts::agent_kernel::CommitFacts {
        schema_version: 1,
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        expected_revision: Revision(expected_revision),
        fencing_token: FencingToken(fence),
        binding_digest: binding_digest(catalog_digest),
        operation_id: OperationId::new(op),
        request_digest: test_digest(&format!("commit:{turn}:{run}:{op}")),
        facts,
    }
}

pub fn decision_request(
    prepared: &PreparedToolCall,
) -> agent_runtime_contracts::agent_kernel::PolicyDecisionRequest {
    agent_runtime_contracts::agent_kernel::PolicyDecisionRequest {
        turn_id: prepared.turn_id.clone(),
        run_id: prepared.run_id.clone(),
        call_id: prepared.call_id.clone(),
        subject: binding(test_digest("catalog")).subject,
        subject_digest: test_digest("subject"),
        final_args: prepared.final_args.clone(),
        args_digest: prepared.args_digest.clone(),
        tool_binding_digest: prepared.tool_binding_digest.clone(),
        policy_generation: 1,
        permission_boundary_digest: test_digest("boundary"),
    }
}

pub fn gate_request(
    prepared: &PreparedToolCall,
    grant_id: &str,
    op: &str,
    fence: u64,
    expected_revision: u64,
    catalog_digest: Digest,
) -> core_contracts::agent_kernel::OpenExecutionGate {
    core_contracts::agent_kernel::OpenExecutionGate {
        schema_version: 1,
        turn_id: prepared.turn_id.clone(),
        run_id: prepared.run_id.clone(),
        call_id: prepared.call_id.clone(),
        subject_digest: test_digest("subject"),
        grant_id: core_contracts::agent_kernel::GrantId::new(grant_id),
        expected_revision: Revision(expected_revision),
        fencing_token: FencingToken(fence),
        binding_digest: binding_digest(catalog_digest),
        args_digest: prepared.args_digest.clone(),
        tool_binding_digest: prepared.tool_binding_digest.clone(),
        permission_boundary_digest: test_digest("boundary"),
        operation_id: OperationId::new(op),
        request_digest: test_digest(&format!("gate:{op}")),
    }
}

pub struct TempDb {
    dir: PathBuf,
}
impl TempDb {
    pub fn path(&self) -> PathBuf {
        self.dir.join("store.sqlite")
    }
    pub fn receipt_path(&self) -> PathBuf {
        self.dir.join("receipt.sqlite")
    }
}
impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
pub fn temp_db() -> TempDb {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|e| e.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "toolport-sdv-{}-{sequence}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    TempDb { dir }
}
