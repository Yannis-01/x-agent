//! Write-back of one validated Turn write domain inside its transaction.
//!
//! Facts are append-only: only the suffix appended by the predicate is
//! inserted and existing fact rows are never updated or deleted. Projection
//! and bookkeeping rows are upserted from the validated draft, and TurnHead
//! advances through a conditional write on the revision loaded at the start
//! of the transaction, so a competing committer can never be overwritten.

use agent_core_spec::TurnId;
use agent_core_spec::agent_kernel::{Digest, ExecutionPermit, KernelError, KernelErrorCode};
use rusqlite::{Transaction, params};

use super::super::state::{SCHEMA_VERSION, TurnState, error};
use super::codec;
use super::map_sqlite;

/// The durable position observed before the predicate ran.
pub(super) struct Baseline {
    pub(super) existed: bool,
    pub(super) revision: u64,
    pub(super) fact_count: usize,
}

impl Baseline {
    /// Captures the pre-transaction position of one loaded Turn.
    pub(super) fn of(loaded: Option<&TurnState>) -> Self {
        match loaded {
            Some(turn) => Self {
                existed: true,
                revision: turn.revision,
                fact_count: turn.facts.len(),
            },
            None => Self {
                existed: false,
                revision: 0,
                fact_count: 0,
            },
        }
    }
}

/// Persists the validated draft of one Turn; any failure rolls back the batch.
pub(super) fn persist_turn(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
    baseline: &Baseline,
) -> Result<(), KernelError> {
    persist_head(transaction, turn_id, turn, baseline)?;
    persist_new_facts(transaction, turn_id, turn, baseline)?;
    persist_runs(transaction, turn_id, turn)?;
    persist_operations(transaction, turn_id, turn)?;
    persist_grants(transaction, turn_id, turn)?;
    persist_calls(transaction, turn_id, turn)?;
    persist_base_outcomes(transaction, turn_id, turn)?;
    persist_resolved(transaction, turn_id, turn)?;
    persist_projections(transaction, turn_id, turn)?;
    Ok(())
}

/// Creates or conditionally advances the TurnHead anchor.
fn persist_head(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
    baseline: &Baseline,
) -> Result<(), KernelError> {
    let revision = codec::counter_to_sql(turn.revision)?;
    let last_commit_seq = codec::counter_to_sql(turn.last_commit_seq)?;
    let last_issued_fence = codec::counter_to_sql(turn.last_issued_fence)?;
    let current_run_id = turn.current_run_id.as_ref().map(|run| run.as_str());
    if baseline.existed {
        let changed = transaction
            .execute(
                "UPDATE kernel_turn_head
                 SET schema_version = ?2, revision = ?3, last_commit_seq = ?4,
                     last_issued_fence = ?5, current_run_id = ?6
                 WHERE turn_id = ?1 AND revision = ?7",
                params![
                    turn_id.as_str(),
                    i64::from(SCHEMA_VERSION),
                    revision,
                    last_commit_seq,
                    last_issued_fence,
                    current_run_id,
                    codec::counter_to_sql(baseline.revision)?,
                ],
            )
            .map_err(map_sqlite)?;
        if changed != 1 {
            return Err(error(
                KernelErrorCode::RevisionConflict,
                "turn head changed under the write transaction",
            ));
        }
    } else {
        transaction
            .execute(
                "INSERT INTO kernel_turn_head
                     (turn_id, schema_version, revision, last_commit_seq,
                      last_issued_fence, current_run_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    turn_id.as_str(),
                    i64::from(SCHEMA_VERSION),
                    revision,
                    last_commit_seq,
                    last_issued_fence,
                    current_run_id,
                ],
            )
            .map_err(map_sqlite)?;
    }
    Ok(())
}

/// Appends exactly the facts the predicate added; earlier rows stay untouched.
fn persist_new_facts(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
    baseline: &Baseline,
) -> Result<(), KernelError> {
    let appended = turn.facts.get(baseline.fact_count..).unwrap_or_default();
    let mut statement = transaction
        .prepare(
            "INSERT INTO kernel_fact
                 (turn_id, commit_seq, fact_id, run_id, call_id, operation_id,
                  occurred_at, payload_digest_json, payload_json, schema_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .map_err(map_sqlite)?;
    for envelope in appended {
        statement
            .execute(params![
                turn_id.as_str(),
                codec::counter_to_sql(envelope.commit_seq.0)?,
                envelope.fact_id.as_str(),
                envelope.run_id.as_str(),
                envelope.call_id.as_ref().map(|call| call.as_str()),
                envelope.operation_id.as_str(),
                envelope.occurred_at.0,
                codec::to_json(&envelope.payload_digest)?,
                codec::to_json(&envelope.fact)?,
                i64::from(SCHEMA_VERSION),
            ])
            .map_err(map_sqlite)?;
    }
    Ok(())
}

fn persist_runs(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO kernel_run_record
                 (turn_id, run_id, binding_json, binding_digest_json, fence,
                  admitted_revision, state_json, terminal_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (turn_id, run_id) DO UPDATE SET
                 binding_json = excluded.binding_json,
                 binding_digest_json = excluded.binding_digest_json,
                 fence = excluded.fence,
                 admitted_revision = excluded.admitted_revision,
                 state_json = excluded.state_json,
                 terminal_json = excluded.terminal_json",
        )
        .map_err(map_sqlite)?;
    for (run_id, run) in &turn.runs {
        statement
            .execute(params![
                turn_id.as_str(),
                run_id.as_str(),
                codec::to_json(&run.binding)?,
                codec::to_json(&run.binding_digest)?,
                codec::counter_to_sql(run.fence)?,
                codec::counter_to_sql(run.admitted_revision)?,
                codec::to_json(&run.state)?,
                run.terminal
                    .map(|terminal| codec::to_json(&terminal))
                    .transpose()?,
            ])
            .map_err(map_sqlite)?;
    }
    Ok(())
}

fn persist_operations(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO kernel_operation
                 (turn_id, operation_id, kind, request_digest_json, receipt_json)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (turn_id, operation_id) DO UPDATE SET
                 kind = excluded.kind,
                 request_digest_json = excluded.request_digest_json,
                 receipt_json = excluded.receipt_json",
        )
        .map_err(map_sqlite)?;
    for (operation_id, operation) in &turn.operations {
        statement
            .execute(params![
                turn_id.as_str(),
                operation_id.as_str(),
                codec::operation_label(operation.kind),
                codec::to_json(&operation.request_digest)?,
                codec::receipt_to_json(&operation.receipt)?,
            ])
            .map_err(map_sqlite)?;
    }
    Ok(())
}

fn persist_grants(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO kernel_grant_mirror
                 (turn_id, grant_id, run_id, call_id, decision, state, grant_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (turn_id, grant_id) DO UPDATE SET
                 run_id = excluded.run_id,
                 call_id = excluded.call_id,
                 decision = excluded.decision,
                 state = excluded.state,
                 grant_json = excluded.grant_json",
        )
        .map_err(map_sqlite)?;
    for (grant_id, mirror) in &turn.grants {
        statement
            .execute(params![
                turn_id.as_str(),
                grant_id.as_str(),
                mirror.grant.run_id.as_str(),
                mirror.grant.call_id.as_str(),
                codec::decision_label(mirror.decision),
                codec::grant_state_to_json(mirror.state)?,
                codec::to_json(&mirror.grant)?,
            ])
            .map_err(map_sqlite)?;
    }
    Ok(())
}

fn persist_calls(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO kernel_call_slot
                 (turn_id, run_id, call_id, args_digest_json, tool_binding_digest_json,
                  phase, permit_id, approval_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (turn_id, run_id, call_id) DO UPDATE SET
                 args_digest_json = excluded.args_digest_json,
                 tool_binding_digest_json = excluded.tool_binding_digest_json,
                 phase = excluded.phase,
                 permit_id = excluded.permit_id,
                 approval_id = excluded.approval_id",
        )
        .map_err(map_sqlite)?;
    for ((run_id, call_id), slot) in &turn.calls {
        statement
            .execute(params![
                turn_id.as_str(),
                run_id.as_str(),
                call_id.as_str(),
                codec::digest_to_json(slot.args_digest.as_ref())?,
                codec::digest_to_json(slot.tool_binding_digest.as_ref())?,
                codec::phase_label(slot.phase),
                slot.permit_id.as_ref().map(|permit| permit.as_str()),
                slot.approval_id.as_ref().map(|approval| approval.as_str()),
            ])
            .map_err(map_sqlite)?;
    }
    Ok(())
}

fn persist_base_outcomes(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO kernel_base_outcome
                 (turn_id, run_id, call_id, fact_id, commit_seq, result_digest_json,
                  permit_id, unknown)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (turn_id, run_id, call_id) DO UPDATE SET
                 fact_id = excluded.fact_id,
                 commit_seq = excluded.commit_seq,
                 result_digest_json = excluded.result_digest_json,
                 permit_id = excluded.permit_id,
                 unknown = excluded.unknown",
        )
        .map_err(map_sqlite)?;
    for ((run_id, call_id), outcome) in &turn.base_outcomes {
        statement
            .execute(params![
                turn_id.as_str(),
                run_id.as_str(),
                call_id.as_str(),
                outcome.fact_id.as_str(),
                codec::counter_to_sql(outcome.commit_seq)?,
                codec::to_json(&outcome.result_digest)?,
                outcome.permit_id.as_ref().map(|permit| permit.as_str()),
                i64::from(u8::from(outcome.unknown)),
            ])
            .map_err(map_sqlite)?;
    }
    Ok(())
}

fn persist_resolved(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO kernel_outcome_resolved (turn_id, source_fact_id, resolved_json)
             VALUES (?1, ?2, ?3)
             ON CONFLICT (turn_id, source_fact_id) DO UPDATE SET
                 resolved_json = excluded.resolved_json",
        )
        .map_err(map_sqlite)?;
    for (source_fact_id, resolved) in &turn.resolved {
        statement
            .execute(params![
                turn_id.as_str(),
                source_fact_id.as_str(),
                codec::to_json(resolved)?,
            ])
            .map_err(map_sqlite)?;
    }
    Ok(())
}

fn persist_projections(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "INSERT INTO kernel_run_projection
                 (turn_id, run_id, latest_reply_fact_id, reply_count, used_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (turn_id, run_id) DO UPDATE SET
                 latest_reply_fact_id = excluded.latest_reply_fact_id,
                 reply_count = excluded.reply_count,
                 used_tokens = excluded.used_tokens",
        )
        .map_err(map_sqlite)?;
    for run_id in turn.runs.keys() {
        let latest_reply = turn
            .latest_reply
            .get(run_id)
            .map(|fact| fact.as_str().to_string());
        let reply_count = turn.reply_count.get(run_id).copied().unwrap_or(0);
        let used_tokens = turn.used_tokens.get(run_id).copied().unwrap_or(0);
        statement
            .execute(params![
                turn_id.as_str(),
                run_id.as_str(),
                latest_reply,
                codec::counter_to_sql(reply_count)?,
                codec::counter_to_sql(used_tokens)?,
            ])
            .map_err(map_sqlite)?;
    }
    Ok(())
}

/// Persists the store-wide mint counters after a successful transaction.
pub(super) fn persist_counters(
    transaction: &Transaction<'_>,
    next_permit: u64,
    next_system_fact: u64,
) -> Result<(), KernelError> {
    let changed = transaction
        .execute(
            "UPDATE kernel_store_counter SET next_permit = ?1, next_system_fact = ?2 WHERE id = 1",
            params![
                codec::counter_to_sql(next_permit)?,
                codec::counter_to_sql(next_system_fact)?,
            ],
        )
        .map_err(map_sqlite)?;
    if changed != 1 {
        return Err(error(
            KernelErrorCode::Internal,
            "durable counter row is missing",
        ));
    }
    Ok(())
}

/// Persists the gate projection of one minted or replayed permit.
pub(super) fn persist_gate_record(
    transaction: &Transaction<'_>,
    permit: &ExecutionPermit,
    request_digest: &Digest,
) -> Result<(), KernelError> {
    transaction
        .execute(
            "INSERT INTO kernel_gate_record
                 (turn_id, grant_id, run_id, call_id, permit_json, operation_id,
                  request_digest_json, revision, commit_seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (turn_id, grant_id) DO UPDATE SET
                 run_id = excluded.run_id,
                 call_id = excluded.call_id,
                 permit_json = excluded.permit_json,
                 operation_id = excluded.operation_id,
                 request_digest_json = excluded.request_digest_json,
                 revision = excluded.revision,
                 commit_seq = excluded.commit_seq",
            params![
                permit.turn_id.as_str(),
                permit.grant_id.as_str(),
                permit.run_id.as_str(),
                permit.call_id.as_str(),
                codec::to_json(permit)?,
                permit.gate_operation_id.as_str(),
                codec::to_json(request_digest)?,
                codec::counter_to_sql(permit.gate_revision.0)?,
                codec::counter_to_sql(permit.gate_commit_seq.0)?,
            ],
        )
        .map_err(map_sqlite)?;
    Ok(())
}
