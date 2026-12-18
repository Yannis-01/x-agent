//! Shared builders for the kernel PolicyService sdv suite. The mirror backend is
//! PR-4's MemoryRunStore / SqliteRunStore; digests reuse the agent-kernel digest
//! module so prepared-call facts and decision requests bind identically.
#![allow(dead_code, unused_imports, unused_macros)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_runtime_contracts::agent_kernel::{
    AdmitRun, GrantMirrorReceipt, GrantMirrorWrite, LoadRun, PolicyDecisionRequest, RunLease,
};
pub use agent_runtime_contracts::agent_kernel::{
    ExecutionGrantMirrorWriter, PolicyService, RunStore,
};
use codeagent_plugin_agent_kernel::digest;
pub use codeagent_plugin_agent_kernel::{MemoryRunStore, SqliteRunStore};
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityGateway, RiskLevel};
use codeagent_plugin_authorization_and_approval::kernel_policy::{
    ApprovalLedger, KernelPolicyAdapter, KernelPolicyAssembly, MemoryApprovalLedger, ToolCapability,
};
use core_contracts::agent_kernel::{
    AttemptId, CallId, Digest, DigestAlgorithm, DurableFact, ExecutionGrant, ExecutionPermit,
    FactId, FencingToken, GrantId, KernelError, ModelBlock, NewFact, OpenExecutionGate,
    OperationId, RunBinding, RunId, RunLimits, SubjectRef, Timestamp, ToolCallIntent,
    UsageSnapshot,
};
use core_contracts::{ModelRef, TurnId};
use futures_util::future::BoxFuture;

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

pub fn binding() -> RunBinding {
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
        tool_catalog_digest: test_digest("catalog"),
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

pub fn binding_digest() -> Digest {
    digest::run_binding_digest(&binding()).unwrap()
}

pub fn new_fact(fact_id: &str, payload: DurableFact) -> NewFact {
    NewFact {
        fact_id: FactId::new(fact_id),
        kind: payload.kind(),
        payload_digest: digest::fact_payload_digest(&payload).unwrap(),
        payload,
        occurred_at: ts(),
    }
}

pub fn admit_request(turn: &str, run: &str, op: &str, expected_revision: Option<u64>) -> AdmitRun {
    AdmitRun {
        confirmed_input: None,
        schema_version: 1,
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        operation_id: OperationId::new(op),
        expected_revision: expected_revision.map(core_contracts::agent_kernel::Revision),
        binding: binding(),
        input: "hello".to_string(),
        request_digest: test_digest(&format!("admit:{turn}:{run}:{op}")),
        initial_facts: Vec::new(),
    }
}

pub fn commit_request(
    turn: &str,
    run: &str,
    op: &str,
    fence: u64,
    expected_revision: u64,
    facts: Vec<NewFact>,
) -> core_contracts::agent_kernel::CommitFacts {
    core_contracts::agent_kernel::CommitFacts {
        schema_version: 1,
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        expected_revision: core_contracts::agent_kernel::Revision(expected_revision),
        fencing_token: FencingToken(fence),
        binding_digest: binding_digest(),
        operation_id: OperationId::new(op),
        request_digest: test_digest(&format!("commit:{turn}:{run}:{op}")),
        facts,
    }
}

pub fn call_prepared(call: &str) -> DurableFact {
    DurableFact::CallPrepared {
        call_id: CallId::new(call),
        tool_name: "tool-a".to_string(),
        final_args: serde_json::json!({"x": 1}),
        args_digest: test_digest("args"),
        tool_binding_digest: test_digest("tool-binding"),
    }
}

pub fn reply(calls: &[&str]) -> DurableFact {
    DurableFact::ModelResponseCommitted {
        model_request_id: "mreq-1".to_string(),
        attempt_id: AttemptId::new("attempt-1"),
        content: vec![ModelBlock::Text("ok".to_string())],
        calls: calls.iter().map(|call| CallId::new(*call)).collect(),
        tool_calls: calls
            .iter()
            .map(|call| ToolCallIntent {
                call_id: CallId::new(*call),
                tool_name: "tool-a".to_string(),
                arguments: serde_json::json!({"x": 1}),
            })
            .collect(),
        usage: UsageSnapshot {
            input_tokens: 10,
            output_tokens: 5,
            total_tokens: 15,
        },
    }
}

pub fn decision_request(turn: &str, run: &str, call: &str) -> PolicyDecisionRequest {
    PolicyDecisionRequest {
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        call_id: CallId::new(call),
        subject: binding().subject,
        subject_digest: binding().subject_digest,
        final_args: serde_json::json!({"x": 1}),
        args_digest: test_digest("args"),
        tool_binding_digest: test_digest("tool-binding"),
        policy_generation: 1,
        permission_boundary_digest: binding().permission_boundary_digest,
    }
}

pub fn gate_request(
    turn: &str,
    run: &str,
    call: &str,
    grant_id: &str,
    op: &str,
    fence: u64,
    expected_revision: u64,
) -> OpenExecutionGate {
    OpenExecutionGate {
        schema_version: 1,
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        call_id: CallId::new(call),
        subject_digest: binding().subject_digest,
        grant_id: GrantId::new(grant_id),
        expected_revision: core_contracts::agent_kernel::Revision(expected_revision),
        fencing_token: FencingToken(fence),
        binding_digest: binding_digest(),
        args_digest: test_digest("args"),
        tool_binding_digest: test_digest("tool-binding"),
        permission_boundary_digest: binding().permission_boundary_digest,
        operation_id: OperationId::new(op),
        request_digest: test_digest(&format!("gate:{turn}:{run}:{call}:{op}")),
    }
}

pub async fn revision<S: RunStore>(store: &S, turn: &str, run: &str) -> u64 {
    store
        .load(LoadRun {
            turn_id: TurnId::new(turn),
            run_id: RunId::new(run),
        })
        .await
        .unwrap()
        .revision
}

pub fn gateway() -> Arc<Mutex<CapabilityGateway>> {
    let gateway = Arc::new(Mutex::new(CapabilityGateway::default()));
    gateway
        .lock()
        .unwrap()
        .register_permissions("tool-plugin", ["tool-exec".to_string()]);
    gateway
}

pub fn tools_map(risk: RiskLevel) -> BTreeMap<String, ToolCapability> {
    let mut tools = BTreeMap::new();
    tools.insert(
        test_digest("tool-binding").value,
        ToolCapability {
            plugin_id: "tool-plugin".to_string(),
            plugin_version: "1".to_string(),
            capability: "tool-exec".to_string(),
            action: "execute".to_string(),
            permissions: BTreeSet::from(["tool-exec".to_string()]),
            risk,
        },
    );
    tools
}

pub struct Harness<S> {
    pub store: Arc<S>,
    pub adapter: KernelPolicyAdapter,
    pub gateway: Arc<Mutex<CapabilityGateway>>,
    pub lease: RunLease,
}

pub fn empty_gateway() -> Arc<Mutex<CapabilityGateway>> {
    Arc::new(Mutex::new(CapabilityGateway::default()))
}

pub fn adapter_with(
    gateway: Arc<Mutex<CapabilityGateway>>,
    ledger: Arc<dyn ApprovalLedger>,
    writer: Arc<dyn ExecutionGrantMirrorWriter>,
    risk: RiskLevel,
) -> KernelPolicyAdapter {
    KernelPolicyAdapter::new(KernelPolicyAssembly {
        approval_deadline: codeagent_plugin_authorization_and_approval::kernel_policy::ApprovalDeadlinePolicy::UntilCancelled,
        gateway,
        ledger,
        writer,
        tools: tools_map(risk),
        legacy_permission_tools: std::collections::BTreeSet::new(),
        tool_verdict: None,
    })
}

pub async fn prepared<S: RunStore>(store: &S) -> RunLease {
    let lease = store
        .admit(admit_request("turn-1", "run-1", "op-admit", None))
        .await
        .unwrap();
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-reply",
            lease.fencing_token.0,
            lease.handle.accepted_revision,
            vec![
                new_fact("fact-prepared", call_prepared("call-1")),
                new_fact("fact-reply", reply(&["call-1"])),
            ],
        ))
        .await
        .unwrap();
    lease
}

pub async fn harness_with_ledger<S: RunStore + ExecutionGrantMirrorWriter + 'static>(
    store: Arc<S>,
    risk: RiskLevel,
    ledger: Arc<dyn ApprovalLedger>,
) -> Harness<S> {
    let gateway = gateway();
    let writer: Arc<dyn ExecutionGrantMirrorWriter> = store.clone();
    let adapter = adapter_with(gateway.clone(), ledger, writer, risk);
    let lease = prepared(store.as_ref()).await;
    Harness {
        store,
        adapter,
        gateway,
        lease,
    }
}

pub async fn harness<S: RunStore + ExecutionGrantMirrorWriter + 'static>(
    store: Arc<S>,
    risk: RiskLevel,
) -> Harness<S> {
    harness_with_ledger(store, risk, Arc::new(MemoryApprovalLedger::new())).await
}

pub fn resolve_request(
    approval_id: &core_contracts::ApprovalId,
    op: &str,
) -> agent_runtime_contracts::agent_kernel::ResolveApproval {
    agent_runtime_contracts::agent_kernel::ResolveApproval {
        approval_id: approval_id.clone(),
        turn_id: TurnId::new("turn-1"),
        run_id: RunId::new("run-1"),
        operation_id: OperationId::new(op),
    }
}

pub async fn need_approval<S: RunStore + ExecutionGrantMirrorWriter + 'static>(
    h: &Harness<S>,
) -> core_contracts::agent_kernel::ApprovalRef {
    match h
        .adapter
        .decide(decision_request("turn-1", "run-1", "call-1"))
        .await
        .unwrap()
    {
        agent_runtime_contracts::agent_kernel::PolicyDecision::NeedApproval(approval) => approval,
        other => panic!("expected NeedApproval, got {other:?}"),
    }
}

/// A mirror writer that always fails, to prove fail-closed behaviour.
pub struct FailingWriter;
impl ExecutionGrantMirrorWriter for FailingWriter {
    fn apply<'a>(
        &'a self,
        _request: GrantMirrorWrite,
    ) -> BoxFuture<'a, Result<GrantMirrorReceipt, KernelError>> {
        Box::pin(async move {
            Err(KernelError::new(
                core_contracts::agent_kernel::KernelErrorCode::Unavailable,
                "mirror down",
            ))
        })
    }
}

pub struct TempDb {
    dir: PathBuf,
}
impl TempDb {
    pub fn path(&self) -> PathBuf {
        self.dir.join("run-store.sqlite")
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
        "policy-sdv-{}-{sequence}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    TempDb { dir }
}

/// Expands one case into a memory-engine and a SQLite-engine test.
macro_rules! sdv_policy {
    ($name:ident, $store:ident, $body:block) => {
        mod $name {
            use super::*;
            async fn case<S: RunStore + ExecutionGrantMirrorWriter + 'static>($store: Arc<S>) $body
            #[tokio::test]
            async fn memory() { case(Arc::new(MemoryRunStore::new())).await; }
            #[tokio::test]
            async fn sqlite() {
                let db = support::temp_db();
                case(Arc::new(SqliteRunStore::open(db.path()).unwrap())).await;
            }
        }
    };
}
