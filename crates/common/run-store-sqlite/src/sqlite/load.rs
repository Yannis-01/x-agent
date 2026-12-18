//! Transactional loads of the durable RunStore state views.
//!
//! Every load runs inside the caller's transaction, so a write transaction
//! re-reads the Turn under its BEGIN IMMEDIATE lock and a read transaction
//! observes one consistent snapshot. Rows decode into the same internal
//! records the in-memory predicates consume; nothing here re-implements a
//! predicate.

use std::collections::HashMap;

use agent_core_spec::agent_kernel::RunState;
use agent_core_spec::agent_kernel::{
    CallId, CommitSeq, Digest, FactEnvelope, FactId, KernelError, KernelErrorCode, OperationId,
    OutcomeResolved, PermitId, PublishBatch, PublishScan, RunBinding, RunId, RunTerminal,
    Timestamp,
};
use agent_core_spec::{ApprovalId, TurnId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::super::state::{
    BaseOutcome, CallSlot, GrantMirror, OperationRecord, RunRecord, SCHEMA_VERSION, TurnState,
    error,
};
use super::codec;
use super::map_sqlite;

/// Store-wide mint counters persisted outside any Turn.
pub(super) struct Counters {
    pub(super) next_permit: u64,
    pub(super) next_system_fact: u64,
}

/// Reads the store-wide counters; the migration seeds exactly one row.
pub(super) fn load_counters(transaction: &Transaction<'_>) -> Result<Counters, KernelError> {
    let (next_permit, next_system_fact): (i64, i64) = transaction
        .query_row(
            "SELECT next_permit, next_system_fact FROM kernel_store_counter WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(map_sqlite)?
        .ok_or_else(|| error(KernelErrorCode::Internal, "durable counter row is missing"))?;
    Ok(Counters {
        next_permit: codec::counter_from_sql(next_permit)?,
        next_system_fact: codec::counter_from_sql(next_system_fact)?,
    })
}

/// Loads one complete Turn write domain, or None when the Turn does not exist.
pub(super) fn load_turn(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
) -> Result<Option<TurnState>, KernelError> {
    let head: Option<(i64, i64, i64, i64, Option<String>)> = transaction
        .query_row(
            "SELECT schema_version, revision, last_commit_seq, last_issued_fence, current_run_id
             FROM kernel_turn_head WHERE turn_id = ?1",
            params![turn_id.as_str()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(map_sqlite)?;
    let Some((schema_version, revision, last_commit_seq, last_issued_fence, current_run_id)) = head
    else {
        return Ok(None);
    };
    if schema_version != i64::from(SCHEMA_VERSION) {
        return Err(error(
            KernelErrorCode::SchemaUnsupported,
            "durable Turn schema version is not supported",
        ));
    }
    let mut turn = TurnState {
        revision: codec::counter_from_sql(revision)?,
        last_commit_seq: codec::counter_from_sql(last_commit_seq)?,
        last_issued_fence: codec::counter_from_sql(last_issued_fence)?,
        current_run_id: current_run_id.map(RunId::new),
        ..TurnState::default()
    };
    load_runs(transaction, turn_id, &mut turn)?;
    load_facts(transaction, turn_id, &mut turn)?;
    load_operations(transaction, turn_id, &mut turn)?;
    load_grants(transaction, turn_id, &mut turn)?;
    load_calls(transaction, turn_id, &mut turn)?;
    load_base_outcomes(transaction, turn_id, &mut turn)?;
    load_resolved(transaction, turn_id, &mut turn)?;
    load_projections(transaction, turn_id, &mut turn)?;
    Ok(Some(turn))
}

/// Loads every Turn head plus its Run records for the recovery scan; other
/// projections stay empty because the scan predicate only reads Runs.
pub(super) fn load_runs_overview(
    transaction: &Transaction<'_>,
) -> Result<HashMap<TurnId, TurnState>, KernelError> {
    let mut turns: HashMap<TurnId, TurnState> = HashMap::new();
    let mut statement = transaction
        .prepare("SELECT turn_id, revision FROM kernel_turn_head")
        .map_err(map_sqlite)?;
    let heads = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(map_sqlite)?;
    for head in heads {
        let (turn_id, revision) = head.map_err(map_sqlite)?;
        turns.insert(
            TurnId::new(turn_id),
            TurnState {
                revision: codec::counter_from_sql(revision)?,
                ..TurnState::default()
            },
        );
    }
    let mut statement = transaction
        .prepare(
            "SELECT turn_id, run_id, binding_json, binding_digest_json, fence,
                    admitted_revision, state_json, terminal_json
             FROM kernel_run_record",
        )
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })
        .map_err(map_sqlite)?;
    for row in rows {
        let (turn_id, run_id, binding, binding_digest, fence, admitted_revision, state, terminal) =
            row.map_err(map_sqlite)?;
        let run = decode_run(
            &binding,
            &binding_digest,
            fence,
            admitted_revision,
            &state,
            terminal,
        )?;
        let turn = turns
            .get_mut(&TurnId::new(turn_id.clone()))
            .ok_or_else(|| error(KernelErrorCode::Internal, "durable run has no Turn head"))?;
        turn.runs.insert(RunId::new(run_id), run);
    }
    Ok(turns)
}

/// Decodes one RunRecord row into the internal record.
fn decode_run(
    binding: &str,
    binding_digest: &str,
    fence: i64,
    admitted_revision: i64,
    state: &str,
    terminal: Option<String>,
) -> Result<RunRecord, KernelError> {
    Ok(RunRecord {
        binding: codec::from_json::<RunBinding>(binding)?,
        binding_digest: codec::from_json::<Digest>(binding_digest)?,
        fence: codec::counter_from_sql(fence)?,
        admitted_revision: codec::counter_from_sql(admitted_revision)?,
        state: codec::from_json::<RunState>(state)?,
        terminal: terminal
            .map(|text| codec::from_json::<RunTerminal>(&text))
            .transpose()?,
    })
}

fn load_runs(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &mut TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "SELECT run_id, binding_json, binding_digest_json, fence, admitted_revision,
                    state_json, terminal_json
             FROM kernel_run_record WHERE turn_id = ?1",
        )
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map(params![turn_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(map_sqlite)?;
    for row in rows {
        let (run_id, binding, binding_digest, fence, admitted_revision, state, terminal) =
            row.map_err(map_sqlite)?;
        let run = decode_run(
            &binding,
            &binding_digest,
            fence,
            admitted_revision,
            &state,
            terminal,
        )?;
        turn.runs.insert(RunId::new(run_id), run);
    }
    Ok(())
}

pub(super) const FACT_FIELDS: &str =
    "commit_seq, fact_id, run_id, call_id, operation_id, occurred_at,
                           payload_digest_json, payload_json, schema_version";

/// Read one page from the durable fact order without loading the Turn projections.
pub(super) fn load_publishable(
    connection: &Connection,
    request: PublishScan,
) -> Result<PublishBatch, KernelError> {
    let limit = usize::try_from(request.limit)
        .ok()
        .filter(|limit| *limit != 0)
        .ok_or_else(|| {
            error(
                KernelErrorCode::InvalidInput,
                "publish scan limit must be positive and addressable",
            )
        })?;
    let after = request.after.map_or(0, |seq| seq.0);
    // No persisted commit sequence can exceed the SQLite integer range.
    let Ok(after) = i64::try_from(after) else {
        return Ok(PublishBatch {
            facts: Vec::new(),
            next: None,
        });
    };
    let mut statement = connection
        .prepare(&format!(
            "SELECT {FACT_FIELDS} FROM kernel_fact
             WHERE turn_id = ?1 AND commit_seq > ?2 ORDER BY commit_seq LIMIT ?3"
        ))
        .map_err(map_sqlite)?;
    let mut rows = statement
        .query(params![
            request.turn_id.as_str(),
            after,
            i64::from(request.limit) + 1
        ])
        .map_err(map_sqlite)?;
    let mut facts = Vec::<FactEnvelope>::new();
    while let Some(row) = rows.next().map_err(map_sqlite)? {
        if facts.len() == limit {
            return Ok(PublishBatch {
                next: facts.last().map(|fact| fact.commit_seq),
                facts,
            });
        }
        reserve_fact(&mut facts)?;
        facts.push(decode_fact(row, &request.turn_id)?);
    }
    Ok(PublishBatch { facts, next: None })
}

fn load_facts(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &mut TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(&format!(
            "SELECT {FACT_FIELDS} FROM kernel_fact WHERE turn_id = ?1 ORDER BY commit_seq"
        ))
        .map_err(map_sqlite)?;
    let mut rows = statement
        .query(params![turn_id.as_str()])
        .map_err(map_sqlite)?;
    while let Some(row) = rows.next().map_err(map_sqlite)? {
        let envelope = decode_fact(row, turn_id)?;
        reserve_fact(&mut turn.facts)?;
        turn.fact_ids.insert(envelope.fact_id.clone());
        turn.facts.push(envelope);
    }
    Ok(())
}

fn reserve_fact(facts: &mut Vec<FactEnvelope>) -> Result<(), KernelError> {
    facts.try_reserve(1).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "unable to allocate the durable fact page",
        )
    })
}

pub(super) fn decode_fact(row: &Row<'_>, turn_id: &TurnId) -> Result<FactEnvelope, KernelError> {
    let schema_version: i64 = row.get(8).map_err(map_sqlite)?;
    if schema_version != i64::from(SCHEMA_VERSION) {
        return Err(error(
            KernelErrorCode::SchemaUnsupported,
            "durable fact schema version is not supported",
        ));
    }
    let call_id: Option<String> = row.get(3).map_err(map_sqlite)?;
    let payload_digest: String = row.get(6).map_err(map_sqlite)?;
    let payload: String = row.get(7).map_err(map_sqlite)?;
    Ok(FactEnvelope {
        schema_version: SCHEMA_VERSION,
        fact_id: FactId::new(row.get::<_, String>(1).map_err(map_sqlite)?),
        turn_id: turn_id.clone(),
        run_id: RunId::new(row.get::<_, String>(2).map_err(map_sqlite)?),
        call_id: call_id.map(CallId::new),
        commit_seq: CommitSeq(codec::counter_from_sql(row.get(0).map_err(map_sqlite)?)?),
        operation_id: OperationId::new(row.get::<_, String>(4).map_err(map_sqlite)?),
        occurred_at: Timestamp(row.get(5).map_err(map_sqlite)?),
        payload_digest: codec::from_json::<Digest>(&payload_digest)?,
        fact: codec::from_json(&payload)?,
    })
}

fn load_operations(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &mut TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "SELECT operation_id, kind, request_digest_json, receipt_json
             FROM kernel_operation WHERE turn_id = ?1",
        )
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map(params![turn_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(map_sqlite)?;
    for row in rows {
        let (operation_id, kind, request_digest, receipt) = row.map_err(map_sqlite)?;
        let kind = codec::operation_from_label(&kind)?;
        turn.operations.insert(
            OperationId::new(operation_id),
            OperationRecord {
                kind,
                request_digest: codec::from_json::<Digest>(&request_digest)?,
                receipt: codec::receipt_from_json(kind, &receipt)?,
            },
        );
    }
    Ok(())
}

fn load_grants(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &mut TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "SELECT grant_id, decision, state, grant_json
             FROM kernel_grant_mirror WHERE turn_id = ?1",
        )
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map(params![turn_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(map_sqlite)?;
    for row in rows {
        let (grant_id, decision, state, grant) = row.map_err(map_sqlite)?;
        let mirror = GrantMirror {
            grant: codec::from_json(&grant)?,
            decision: codec::decision_from_label(&decision)?,
            state: codec::grant_state_from_json(state)?,
        };
        turn.grants.insert(
            agent_core_spec::agent_kernel::GrantId::new(grant_id),
            mirror,
        );
    }
    Ok(())
}

fn load_calls(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &mut TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "SELECT run_id, call_id, args_digest_json, tool_binding_digest_json, phase,
                    permit_id, approval_id
             FROM kernel_call_slot WHERE turn_id = ?1",
        )
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map(params![turn_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(map_sqlite)?;
    for row in rows {
        let (run_id, call_id, args_digest, tool_binding_digest, phase, permit_id, approval_id) =
            row.map_err(map_sqlite)?;
        let slot = CallSlot {
            args_digest: codec::digest_from_json(args_digest)?,
            tool_binding_digest: codec::digest_from_json(tool_binding_digest)?,
            phase: codec::phase_from_label(&phase)?,
            permit_id: permit_id.map(PermitId::new),
            approval_id: approval_id.map(ApprovalId::new),
        };
        turn.calls
            .insert((RunId::new(run_id), CallId::new(call_id)), slot);
    }
    Ok(())
}

fn load_base_outcomes(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &mut TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "SELECT run_id, call_id, fact_id, commit_seq, result_digest_json, permit_id, unknown
             FROM kernel_base_outcome WHERE turn_id = ?1",
        )
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map(params![turn_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })
        .map_err(map_sqlite)?;
    for row in rows {
        let (run_id, call_id, fact_id, commit_seq, result_digest, permit_id, unknown) =
            row.map_err(map_sqlite)?;
        let outcome = BaseOutcome {
            fact_id: FactId::new(fact_id),
            commit_seq: codec::counter_from_sql(commit_seq)?,
            result_digest: codec::from_json::<Digest>(&result_digest)?,
            permit_id: permit_id.map(PermitId::new),
            unknown: unknown != 0,
        };
        turn.base_outcomes
            .insert((RunId::new(run_id), CallId::new(call_id)), outcome);
    }
    Ok(())
}

fn load_resolved(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &mut TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "SELECT source_fact_id, resolved_json FROM kernel_outcome_resolved WHERE turn_id = ?1",
        )
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map(params![turn_id.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(map_sqlite)?;
    for row in rows {
        let (source_fact_id, resolved) = row.map_err(map_sqlite)?;
        turn.resolved.insert(
            FactId::new(source_fact_id),
            codec::from_json::<OutcomeResolved>(&resolved)?,
        );
    }
    Ok(())
}

fn load_projections(
    transaction: &Transaction<'_>,
    turn_id: &TurnId,
    turn: &mut TurnState,
) -> Result<(), KernelError> {
    let mut statement = transaction
        .prepare(
            "SELECT run_id, latest_reply_fact_id, reply_count, used_tokens
             FROM kernel_run_projection WHERE turn_id = ?1",
        )
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map(params![turn_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(map_sqlite)?;
    for row in rows {
        let (run_id, latest_reply, reply_count, used_tokens) = row.map_err(map_sqlite)?;
        let run_id = RunId::new(run_id);
        if let Some(fact_id) = latest_reply {
            turn.latest_reply
                .insert(run_id.clone(), FactId::new(fact_id));
        }
        turn.reply_count
            .insert(run_id.clone(), codec::counter_from_sql(reply_count)?);
        turn.used_tokens
            .insert(run_id, codec::counter_from_sql(used_tokens)?);
    }
    Ok(())
}
