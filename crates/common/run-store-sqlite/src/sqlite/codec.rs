//! Row codec of the durable RunStore: JSON DTO columns, stable internal
//! labels and overflow-checked counter conversions.
//!
//! Contract DTOs round-trip through their serde projections; internal
//! projections use fixed labels so a corrupt or unknown label fails closed
//! instead of silently defaulting.

use agent_core_spec::agent_kernel::{
    CommitReceipt, Digest, ExecutionPermit, GrantState, KernelError, KernelErrorCode,
};
use agent_core_spec::agent_kernel::{GrantMirrorReceipt, RunLease};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::super::state::{CallPhase, MirrorDecision, OperationKind, Receipt, error};

/// Serializes one DTO into its durable JSON column form.
pub(super) fn to_json<T: Serialize>(value: &T) -> Result<String, KernelError> {
    serde_json::to_string(value)
        .map_err(|_| error(KernelErrorCode::Internal, "durable record encoding failed"))
}

/// Deserializes one durable JSON column; corrupt text fails closed.
pub(super) fn from_json<T: DeserializeOwned>(text: &str) -> Result<T, KernelError> {
    serde_json::from_str(text).map_err(|_| {
        error(
            KernelErrorCode::Internal,
            "durable record payload is corrupt",
        )
    })
}

/// Converts one durable counter into the engine integer range without wrap.
pub(super) fn counter_to_sql(value: u64) -> Result<i64, KernelError> {
    i64::try_from(value).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "counter exceeds the durable engine range; writes are refused",
        )
    })
}

/// Reads one durable counter back; a negative row is corruption, not a wrap.
pub(super) fn counter_from_sql(value: i64) -> Result<u64, KernelError> {
    u64::try_from(value).map_err(|_| error(KernelErrorCode::Internal, "durable counter is corrupt"))
}

/// Stable durable label of one call phase.
pub(super) fn phase_label(phase: CallPhase) -> &'static str {
    match phase {
        CallPhase::Prepared => "prepared",
        CallPhase::WaitingApproval => "waiting_approval",
        CallPhase::Approved => "approved",
        CallPhase::Denied => "denied",
        CallPhase::Gated => "gated",
    }
}

/// Parses one durable call phase label; unknown labels fail closed.
pub(super) fn phase_from_label(label: &str) -> Result<CallPhase, KernelError> {
    match label {
        "prepared" => Ok(CallPhase::Prepared),
        "waiting_approval" => Ok(CallPhase::WaitingApproval),
        "approved" => Ok(CallPhase::Approved),
        "denied" => Ok(CallPhase::Denied),
        "gated" => Ok(CallPhase::Gated),
        _ => Err(error(
            KernelErrorCode::Internal,
            "durable call phase is corrupt",
        )),
    }
}

/// Stable durable label of one mirror decision category.
pub(super) fn decision_label(decision: MirrorDecision) -> &'static str {
    decision.label()
}

/// Parses one durable mirror decision label; unknown labels fail closed.
pub(super) fn decision_from_label(label: &str) -> Result<MirrorDecision, KernelError> {
    match label {
        "allow" => Ok(MirrorDecision::Allow),
        "deny" => Ok(MirrorDecision::Deny),
        "pending" => Ok(MirrorDecision::Pending),
        _ => Err(error(
            KernelErrorCode::Internal,
            "durable mirror decision is corrupt",
        )),
    }
}

/// Stable durable label of one operation category.
pub(super) fn operation_label(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Admit => "admit",
        OperationKind::Resume => "resume",
        OperationKind::Commit => "commit",
        OperationKind::Gate => "gate",
        OperationKind::Mirror => "mirror",
    }
}

/// Parses one durable operation category label; unknown labels fail closed.
pub(super) fn operation_from_label(label: &str) -> Result<OperationKind, KernelError> {
    match label {
        "admit" => Ok(OperationKind::Admit),
        "resume" => Ok(OperationKind::Resume),
        "commit" => Ok(OperationKind::Commit),
        "gate" => Ok(OperationKind::Gate),
        "mirror" => Ok(OperationKind::Mirror),
        _ => Err(error(
            KernelErrorCode::Internal,
            "durable operation kind is corrupt",
        )),
    }
}

/// Encodes one operation receipt as the JSON of its category DTO.
pub(super) fn receipt_to_json(receipt: &Receipt) -> Result<String, KernelError> {
    match receipt {
        Receipt::Lease(lease) => to_json(lease),
        Receipt::Commit(commit) => to_json(commit),
        Receipt::Gate(permit) => to_json(permit),
        Receipt::Mirror(mirror) => to_json(mirror),
    }
}

/// Decodes one operation receipt under its persisted category.
pub(super) fn receipt_from_json(kind: OperationKind, text: &str) -> Result<Receipt, KernelError> {
    match kind {
        OperationKind::Admit | OperationKind::Resume => {
            Ok(Receipt::Lease(from_json::<RunLease>(text)?))
        }
        OperationKind::Commit => Ok(Receipt::Commit(from_json::<CommitReceipt>(text)?)),
        OperationKind::Gate => Ok(Receipt::Gate(from_json::<ExecutionPermit>(text)?)),
        OperationKind::Mirror => Ok(Receipt::Mirror(from_json::<GrantMirrorReceipt>(text)?)),
    }
}

/// Encodes the optional execution state of one grant mirror.
pub(super) fn grant_state_to_json(
    state: Option<GrantState>,
) -> Result<Option<String>, KernelError> {
    state.map(|value| to_json(&value)).transpose()
}

/// Decodes the optional execution state of one grant mirror.
pub(super) fn grant_state_from_json(
    text: Option<String>,
) -> Result<Option<GrantState>, KernelError> {
    text.map(|value| from_json::<GrantState>(&value))
        .transpose()
}

/// Encodes one optional digest column.
pub(super) fn digest_to_json(digest: Option<&Digest>) -> Result<Option<String>, KernelError> {
    digest.map(to_json).transpose()
}

/// Decodes one optional digest column.
pub(super) fn digest_from_json(text: Option<String>) -> Result<Option<Digest>, KernelError> {
    text.map(|value| from_json::<Digest>(&value)).transpose()
}
