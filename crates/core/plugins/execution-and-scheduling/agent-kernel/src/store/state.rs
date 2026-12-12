//! Internal durable records of the in-memory reference RunStore.
//!
//! Logical records follow storage_and_policy.md 5.1: TurnHead counters,
//! RunRecord/RunBinding, FactRecord, CallRecord/GateRecord projections,
//! OperationRecord and GrantMirrorRecord. Everything derives from committed
//! facts or atomic bookkeeping; nothing here is a public DTO.

use std::collections::{HashMap, HashSet};

use agent_runtime_contracts::agent_kernel::{
    GrantMirrorReceipt, RunHandle, RunLease, RunState,
};
use chrono::{DateTime, SecondsFormat, Utc};
use core_contracts::agent_kernel::{
    CallId, CommitReceipt, Digest, ExecutionGrant, ExecutionPermit, FactEnvelope, FactId,
    GrantId, GrantState, KernelError, KernelErrorCode, OperationId, OutcomeResolved, PermitId,
    RunBinding, RunId, RunTerminal, Timestamp,
};
use core_contracts::{ApprovalId, TurnId};

/// Supported schema version of every write request and durable record.
pub(crate) const SCHEMA_VERSION: u32 = 1;

/// The five mirror decision categories readable by the gate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MirrorDecision {
    Allow,
    Deny,
    Pending,
}

impl MirrorDecision {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Pending => "pending",
        }
    }
}

/// Restricted grant mirror: decision state plus independent execution state.
#[derive(Clone, Debug)]
pub(crate) struct GrantMirror {
    pub(crate) grant: ExecutionGrant,
    pub(crate) decision: MirrorDecision,
    /// Execution state; None for Always grants, which never open a gate.
    pub(crate) state: Option<GrantState>,
}

/// Observable preparation/approval projection of one call slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CallPhase {
    Prepared,
    WaitingApproval,
    Approved,
    Denied,
    Gated,
}

/// CallRecord projection: ownership, final digests, approval and gate links.
#[derive(Clone, Debug)]
pub(crate) struct CallSlot {
    pub(crate) args_digest: Option<Digest>,
    pub(crate) tool_binding_digest: Option<Digest>,
    pub(crate) phase: CallPhase,
    pub(crate) permit_id: Option<PermitId>,
    pub(crate) approval_id: Option<ApprovalId>,
}

impl CallSlot {
    pub(crate) fn new() -> Self {
        Self {
            args_digest: None,
            tool_binding_digest: None,
            phase: CallPhase::Prepared,
            permit_id: None,
            approval_id: None,
        }
    }
}

/// RunRecord: immutable binding, current fence and terminal projection.
#[derive(Clone, Debug)]
pub(crate) struct RunRecord {
    pub(crate) binding: RunBinding,
    pub(crate) binding_digest: Digest,
    pub(crate) fence: u64,
    pub(crate) admitted_revision: u64,
    pub(crate) state: RunState,
    pub(crate) terminal: Option<RunTerminal>,
}

/// The single base ToolOutcome projection of one call.
#[derive(Clone, Debug)]
pub(crate) struct BaseOutcome {
    pub(crate) fact_id: FactId,
    pub(crate) commit_seq: u64,
    pub(crate) result_digest: Digest,
    pub(crate) permit_id: Option<PermitId>,
    pub(crate) unknown: bool,
}

/// Operation categories sharing one Turn-scoped idempotency namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OperationKind {
    Admit,
    Resume,
    Commit,
    Gate,
    Mirror,
}

/// Persisted receipt of one idempotent operation.
#[derive(Clone, Debug)]
pub(crate) enum Receipt {
    Lease(RunLease),
    Commit(CommitReceipt),
    Gate(ExecutionPermit),
    Mirror(GrantMirrorReceipt),
}

/// OperationRecord: (turn_id, operation_id) unique across all categories.
#[derive(Clone, Debug)]
pub(crate) struct OperationRecord {
    pub(crate) kind: OperationKind,
    pub(crate) request_digest: Digest,
    pub(crate) receipt: Receipt,
}

/// TurnHead plus all Turn-scoped records; the serializable write domain.
#[derive(Clone, Debug, Default)]
pub(crate) struct TurnState {
    pub(crate) revision: u64,
    pub(crate) last_commit_seq: u64,
    pub(crate) last_issued_fence: u64,
    pub(crate) current_run_id: Option<RunId>,
    pub(crate) runs: HashMap<RunId, RunRecord>,
    /// Committed facts in Turn commit order; append-only.
    pub(crate) facts: Vec<FactEnvelope>,
    pub(crate) fact_ids: HashSet<FactId>,
    pub(crate) operations: HashMap<OperationId, OperationRecord>,
    pub(crate) grants: HashMap<GrantId, GrantMirror>,
    pub(crate) calls: HashMap<(RunId, CallId), CallSlot>,
    pub(crate) base_outcomes: HashMap<(RunId, CallId), BaseOutcome>,
    /// Append-only resolutions keyed by the original OutcomeUnknown fact.
    pub(crate) resolved: HashMap<FactId, OutcomeResolved>,
    pub(crate) latest_reply: HashMap<RunId, FactId>,
    pub(crate) reply_count: HashMap<RunId, u64>,
    pub(crate) used_tokens: HashMap<RunId, u64>,
}

/// Whole-store state behind one mutex: Turn write domains plus mint counters.
#[derive(Clone, Debug, Default)]
pub(crate) struct StoreState {
    pub(crate) turns: HashMap<TurnId, TurnState>,
    pub(crate) next_permit: u64,
    pub(crate) next_system_fact: u64,
}

pub(crate) fn error(code: KernelErrorCode, message: impl Into<String>) -> KernelError {
    KernelError::new(code, message)
}

pub(crate) fn invalid(message: impl Into<String>) -> KernelError {
    error(KernelErrorCode::InvalidInput, message)
}

/// Current UTC timestamp in the candidate RFC 3339 millisecond convention.
pub(crate) fn now_timestamp() -> Timestamp {
    Timestamp(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Parses a candidate RFC 3339 timestamp; invalid text fails closed.
pub(crate) fn parse_timestamp(value: &Timestamp) -> Result<DateTime<Utc>, KernelError> {
    DateTime::parse_from_rfc3339(&value.0)
        .map(|parsed| parsed.with_timezone(&Utc))
        .map_err(|_| invalid("timestamp must be RFC 3339"))
}

/// Checks a write request schema version against the supported set.
pub(crate) fn check_schema(version: u32) -> Result<(), KernelError> {
    if version != SCHEMA_VERSION {
        return Err(error(
            KernelErrorCode::SchemaUnsupported,
            "only schema version 1 is supported",
        ));
    }
    Ok(())
}

/// Validates one opaque kernel identifier.
pub(crate) fn check_id(value: &str) -> Result<(), KernelError> {
    core_contracts::agent_kernel::validate_kernel_id(value)
}

/// Overflow-checked counter increment; wrapping is never allowed.
pub(crate) fn increment(value: u64) -> Result<u64, KernelError> {
    value.checked_add(1).ok_or_else(|| {
        error(
            KernelErrorCode::ResourceExhausted,
            "turn counter overflow; writes are refused",
        )
    })
}

/// Builds the public handle of one admitted Run.
pub(crate) fn handle_of(turn_id: &TurnId, run: &RunRecord, run_id: &RunId) -> RunHandle {
    RunHandle {
        schema_version: SCHEMA_VERSION,
        turn_id: turn_id.clone(),
        run_id: run_id.clone(),
        accepted_revision: run.admitted_revision,
    }
}
