//! Shared builders of the sdv suites: one immutable binding, deterministic
//! digests and request constructors following the candidate contract DTOs.

// 每个测试文件各自编译一份本模块，其中只有该文件用到的辅助函数、宏与引擎会被用到。
#![allow(dead_code, unused_imports, unused_macros)]

#[path = "mocks.rs"]
pub mod mocks;

#[path = "publication.rs"]
pub mod publication;

#[path = "journal_publication_bus.rs"]
pub mod journal_publication_bus;
pub use journal_publication_bus::JournalPublicationBus;

#[path = "conformance.rs"]
pub mod conformance;

#[path = "perf.rs"]
pub mod perf;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_runtime_contracts::agent_kernel::{
    AdmitRun, GrantMirrorWrite, PolicyDecision, PolicyDecisionRequest, ResumeRun, RunLease,
};
pub use agent_runtime_contracts::agent_kernel::{ExecutionGrantMirrorWriter, RunStore};
use codeagent_plugin_agent_kernel::digest;
pub use codeagent_plugin_agent_kernel::{MemoryRunStore, SqliteRunStore};
use core_contracts::agent_kernel::{
    AttemptId, BarrierRequest, CallId, CommitFacts, Digest, DigestAlgorithm, DurableFact,
    ExecutionGrant, FactEnvelope, FactId, FencingToken, GrantId, GrantKind, LocalOutcomeEvidence,
    ModelBlock, NewFact, OpenExecutionGate, OperationId, PermitId, RunBinding, RunId, RunLimits,
    SubjectRef, Timestamp, ToolOutcome, ToolResultData, UsageSnapshot,
};
use core_contracts::{ApprovalId, ModelRef, TurnId};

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

pub async fn admit<S: RunStore>(store: &S, turn: &str, run: &str, op: &str) -> RunLease {
    store
        .admit(admit_request(turn, run, op, None))
        .await
        .unwrap()
}

pub fn resume_request(turn: &str, run: &str, op: &str, expected_revision: u64) -> ResumeRun {
    ResumeRun {
        schema_version: 1,
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        operation_id: OperationId::new(op),
        expected_revision: core_contracts::agent_kernel::Revision(expected_revision),
        binding_digest: binding_digest(),
        subject_digest: binding().subject_digest,
        request_digest: test_digest(&format!("resume:{turn}:{run}:{op}")),
    }
}

pub fn commit_request(
    turn: &str,
    run: &str,
    op: &str,
    fence: u64,
    expected_revision: u64,
    facts: Vec<NewFact>,
) -> CommitFacts {
    CommitFacts {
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
            .map(|call| core_contracts::agent_kernel::ToolCallIntent {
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

pub fn succeeded_outcome(call: &str, permit: Option<&str>) -> DurableFact {
    let outcome = ToolOutcome::Succeeded(ToolResultData {
        content: serde_json::json!({"ok": true}),
    });
    DurableFact::ToolOutcomeCommitted {
        call_id: CallId::new(call),
        permit_id: permit.map(PermitId::new),
        result_digest: digest::tool_outcome_digest(&outcome).unwrap(),
        outcome,
    }
}

pub fn unknown_outcome(call: &str, permit: &str) -> DurableFact {
    let outcome = ToolOutcome::OutcomeUnknown(core_contracts::agent_kernel::UnknownOutcomeData {
        reason: "receipt-unavailable".to_string(),
        discovered_at: ts(),
        receipt_queryable: true,
    });
    DurableFact::ToolOutcomeCommitted {
        call_id: CallId::new(call),
        permit_id: Some(PermitId::new(permit)),
        result_digest: digest::tool_outcome_digest(&outcome).unwrap(),
        outcome,
    }
}

pub fn grant(turn: &str, run: &str, call: &str, grant_id: &str) -> ExecutionGrant {
    ExecutionGrant {
        schema_version: 1,
        grant_id: GrantId::new(grant_id),
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        call_id: CallId::new(call),
        subject_digest: binding().subject_digest,
        args_digest: test_digest("args"),
        tool_binding_digest: test_digest("tool-binding"),
        policy_generation: 1,
        permission_boundary_digest: binding().permission_boundary_digest,
        kind: GrantKind::Once,
        issued_at: ts(),
        expires_at: None,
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

pub fn mirror_allow_write(
    turn: &str,
    run: &str,
    call: &str,
    grant: ExecutionGrant,
    op: &str,
) -> GrantMirrorWrite {
    GrantMirrorWrite {
        decision_request: decision_request(turn, run, call),
        decision: PolicyDecision::Allow(grant),
        operation_id: OperationId::new(op),
        request_digest: test_digest(&format!("mirror:{turn}:{run}:{call}:{op}")),
    }
}

pub async fn mirror_allow<S: ExecutionGrantMirrorWriter>(
    store: &S,
    turn: &str,
    run: &str,
    call: &str,
    grant_id: &str,
    op: &str,
) -> u64 {
    let receipt = store
        .apply(mirror_allow_write(
            turn,
            run,
            call,
            grant(turn, run, call, grant_id),
            op,
        ))
        .await
        .unwrap();
    receipt.turn_revision.0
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

pub fn barrier_request(
    turn: &str,
    run: &str,
    fence: u64,
    expected_revision: u64,
    reply_fact_id: Option<&str>,
    locally_returned: Vec<LocalOutcomeEvidence>,
) -> BarrierRequest {
    BarrierRequest {
        turn_id: TurnId::new(turn),
        run_id: RunId::new(run),
        fencing_token: FencingToken(fence),
        expected_revision: core_contracts::agent_kernel::Revision(expected_revision),
        binding_digest: binding_digest(),
        reply_fact_id: reply_fact_id.map(FactId::new),
        locally_returned,
    }
}

pub fn local_evidence(
    call: &str,
    result_digest: Digest,
    permit: Option<&str>,
) -> LocalOutcomeEvidence {
    LocalOutcomeEvidence {
        call_id: CallId::new(call),
        result_digest,
        permit_id: permit.map(PermitId::new),
        receipt_digest: None,
    }
}

pub fn approval_pending(call: &str, approval: &str) -> DurableFact {
    DurableFact::ApprovalPending {
        approval: core_contracts::agent_kernel::ApprovalRef {
            approval_id: ApprovalId::new(approval),
            turn_id: TurnId::new("turn-1"),
            run_id: RunId::new("run-1"),
            call_id: CallId::new(call),
            args_digest: test_digest("args"),
            tool_binding_digest: test_digest("tool-binding"),
            requested_at: ts(),
        },
    }
}

/// Admits a Run, commits one prepared call plus its reply, and mirrors an
/// Active Once grant; returns the lease and the revision after the mirror.
pub async fn setup_approved_call<S: RunStore + ExecutionGrantMirrorWriter>(
    store: &S,
    turn: &str,
    run: &str,
    call: &str,
    grant_id: &str,
) -> (RunLease, u64) {
    let lease = admit(store, turn, run, "op-admit").await;
    let facts = vec![
        new_fact("fact-prepared", call_prepared(call)),
        new_fact("fact-reply", reply(&[call])),
    ];
    store
        .commit(commit_request(
            turn,
            run,
            "op-reply",
            lease.fencing_token.0,
            lease.handle.accepted_revision,
            facts,
        ))
        .await
        .unwrap();
    let revision = mirror_allow(store, turn, run, call, grant_id, "op-mirror").await;
    (lease, revision)
}

/// All committed facts of one Turn in commit order.
pub async fn facts<S: RunStore>(store: &S, turn: &str) -> Vec<FactEnvelope> {
    store
        .history(agent_runtime_contracts::agent_kernel::HistoryQuery {
            turn_id: TurnId::new(turn),
            run_id: None,
            after_commit_seq: None,
            limit: 1_000,
        })
        .await
        .unwrap()
        .facts
}

/// Current Turn revision observed through a consistent Run snapshot.
pub async fn revision<S: RunStore>(store: &S, turn: &str, run: &str) -> u64 {
    store
        .load(agent_runtime_contracts::agent_kernel::LoadRun {
            turn_id: TurnId::new(turn),
            run_id: RunId::new(run),
        })
        .await
        .unwrap()
        .revision
}

/// Expands one sdv case body into a generic case plus one test per engine:
/// the in-memory reference and the durable SQLite backend. The body keeps
/// using `store` by reference; each wrapper owns a fresh store instance.
macro_rules! sdv_dual {
    ($name:ident, $store:ident, $body:block) => {
        mod $name {
            use super::*;

            async fn case<S: RunStore + ExecutionGrantMirrorWriter>($store: S) $body

            #[tokio::test]
            async fn memory() {
                case(MemoryRunStore::new()).await;
            }

            #[tokio::test]
            async fn sqlite() {
                let db = support::temp_db();
                case(support::sqlite_store_at(db.path())).await;
            }
        }
    };
}

/// One isolated temporary database directory removed when the guard drops.
pub struct TempDb {
    dir: PathBuf,
}

impl TempDb {
    /// The database file path inside the temporary directory.
    pub fn path(&self) -> PathBuf {
        self.dir.join("run-store.sqlite")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Creates a unique temporary database directory for one test instance.
pub fn temp_db() -> TempDb {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kernel-sdv-{}-{sequence}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    TempDb { dir }
}

/// Opens one durable SQLite store at the given path.
pub fn sqlite_store_at(path: impl AsRef<Path>) -> SqliteRunStore {
    SqliteRunStore::open(path).unwrap()
}
