//! Consistent reads: load, history, the pre-send barrier and bounded scans.
//!
//! All reads observe committed facts only, under the same lock that
//! serializes writes, so each call sees one consistent snapshot. The barrier
//! never appends facts, never advances revision/commit_seq and never waits
//! for a journal (commit_and_recovery.md 3.4).

use std::collections::HashMap;

use agent_core_spec::TurnId;
use agent_core_spec::agent_kernel::{
    BarrierReceipt, BarrierRequest, CallId, CommitSeq, DurableFact, FactEnvelope, KernelError,
    KernelErrorCode, LocalOutcomeEvidence, Revision, RunId,
};
use agent_core_spec::agent_kernel::{
    HistoryPage, HistoryQuery, LoadRun, PublishBatch, PublishScan, RecoveryBatch, RecoveryScan,
    RunHandle, RunSnapshot,
};

use super::state::{SCHEMA_VERSION, StoreState, TurnState, error, handle_of, invalid};

/// Loads a consistent Run snapshot at the current Turn revision.
pub(crate) fn load(state: &StoreState, request: LoadRun) -> Result<RunSnapshot, KernelError> {
    let turn = state
        .turns
        .get(&request.turn_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "turn does not exist"))?;
    let run = turn
        .runs
        .get(&request.run_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "run does not exist"))?;
    Ok(RunSnapshot {
        handle: handle_of(&request.turn_id, run, &request.run_id),
        binding: run.binding.clone(),
        revision: turn.revision,
        state: run.state,
    })
}

/// Reads one bounded page of committed facts in Turn commit order.
pub(crate) fn history(state: &StoreState, query: HistoryQuery) -> Result<HistoryPage, KernelError> {
    if query.limit == 0 {
        return Err(invalid("history limit must be positive"));
    }
    let Some(turn) = state.turns.get(&query.turn_id) else {
        return Ok(HistoryPage {
            facts: Vec::new(),
            next: None,
        });
    };
    let matching: Vec<&FactEnvelope> = turn
        .facts
        .iter()
        .filter(|envelope| match &query.run_id {
            Some(run_id) => &envelope.run_id == run_id,
            None => true,
        })
        .filter(|envelope| match query.after_commit_seq {
            Some(after) => envelope.commit_seq > after,
            None => true,
        })
        .collect();
    page_of_facts(&matching, query.limit)
}

/// Builds one bounded page plus the next scan position from ordered facts.
fn page_of_facts(matching: &[&FactEnvelope], limit: u32) -> Result<HistoryPage, KernelError> {
    let limit = usize::try_from(limit)
        .map_err(|_| invalid("page limit is outside the addressable range"))?;
    let mut facts = Vec::new();
    facts.try_reserve(limit.min(matching.len())).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "unable to allocate the history page",
        )
    })?;
    for envelope in matching.iter().take(limit) {
        facts.push((*envelope).clone());
    }
    let next = if matching.len() > limit {
        facts.last().map(|envelope| envelope.commit_seq)
    } else {
        None
    };
    Ok(HistoryPage { facts, next })
}

/// Bounded publish scan located by turn_id plus after_commit_seq.
pub(crate) fn publish_scan(
    state: &StoreState,
    request: PublishScan,
) -> Result<PublishBatch, KernelError> {
    if request.limit == 0 {
        return Err(invalid("publish scan limit must be positive"));
    }
    let Some(turn) = state.turns.get(&request.turn_id) else {
        return Ok(PublishBatch {
            facts: Vec::new(),
            next: None,
        });
    };
    let matching: Vec<&FactEnvelope> = turn
        .facts
        .iter()
        .filter(|envelope| match request.after {
            Some(after) => envelope.commit_seq > after,
            None => true,
        })
        .collect();
    let page = page_of_facts(&matching, request.limit)?;
    Ok(PublishBatch {
        facts: page.facts,
        next: page.next,
    })
}

/// Bounded recovery scan over committed, non-terminated Runs in stable
/// run_id order. Scanning never holds a cross-page snapshot.
pub(crate) fn recovery_scan(
    state: &StoreState,
    request: RecoveryScan,
) -> Result<RecoveryBatch, KernelError> {
    if request.limit == 0 {
        return Err(invalid("recovery scan limit must be positive"));
    }
    let mut candidates: Vec<(RunId, TurnId, u64)> = Vec::new();
    for (turn_id, turn) in &state.turns {
        for (run_id, run) in &turn.runs {
            if run.terminal.is_none() {
                candidates.push((run_id.clone(), turn_id.clone(), run.admitted_revision));
            }
        }
    }
    candidates.sort_by(|left, right| {
        left.0
            .as_str()
            .cmp(right.0.as_str())
            .then_with(|| left.1.as_str().cmp(right.1.as_str()))
    });
    let candidates: Vec<(RunId, TurnId, u64)> = candidates
        .into_iter()
        .filter(|(run_id, _, _)| match &request.after {
            Some(after) => run_id.as_str() > after.as_str(),
            None => true,
        })
        .collect();
    let limit = usize::try_from(request.limit)
        .map_err(|_| invalid("page limit is outside the addressable range"))?;
    let mut runs = Vec::new();
    runs.try_reserve(limit.min(candidates.len())).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "unable to allocate the recovery page",
        )
    })?;
    for (run_id, turn_id, accepted_revision) in candidates.iter().take(limit) {
        runs.push(RunHandle {
            schema_version: SCHEMA_VERSION,
            turn_id: turn_id.clone(),
            run_id: run_id.clone(),
            accepted_revision: *accepted_revision,
        });
    }
    let next = if candidates.len() > limit {
        runs.last().map(|handle| handle.run_id.clone())
    } else {
        None
    };
    Ok(RecoveryBatch { runs, next })
}

/// The pre-send barrier: a joint check of Loop-local evidence and durable
/// state on one consistent snapshot; never a write transaction.
pub(crate) fn barrier(
    state: &StoreState,
    request: BarrierRequest,
) -> Result<BarrierReceipt, KernelError> {
    let turn = state
        .turns
        .get(&request.turn_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "turn does not exist"))?;
    if turn.current_run_id.as_ref() != Some(&request.run_id) {
        return Err(error(
            KernelErrorCode::StaleRun,
            "run is not the current writer",
        ));
    }
    let run = turn
        .runs
        .get(&request.run_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "run does not exist"))?;
    if run.fence != request.fencing_token.0 {
        return Err(error(KernelErrorCode::StaleRun, "fencing token is stale"));
    }
    if run.binding_digest != request.binding_digest {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "run binding drifted",
        ));
    }
    if turn.revision != request.expected_revision.0 {
        return Err(error(
            KernelErrorCode::RevisionConflict,
            "turn revision drifted",
        ));
    }
    if run.terminal.is_some() {
        return Err(error(KernelErrorCode::RunTerminated, "run is terminated"));
    }
    // Budget bounds of the next model step against the immutable binding.
    if let Some(max_tokens) = run.binding.limits.max_total_tokens {
        let used = turn.used_tokens.get(&request.run_id).copied().unwrap_or(0);
        if used > max_tokens {
            return Err(error(
                KernelErrorCode::BudgetExceeded,
                "token budget exhausted",
            ));
        }
    }
    if let Some(max_turns) = run.binding.limits.max_turns {
        let replies = turn.reply_count.get(&request.run_id).copied().unwrap_or(0);
        if replies >= max_turns {
            return Err(error(
                KernelErrorCode::BudgetExceeded,
                "turn budget exhausted",
            ));
        }
    }
    let calls = reply_calls(turn, &request)?;
    // Every slot of the reply has exactly one base outcome; the commit path
    // already forbids duplicates, so a missing slot is the only gap here.
    let mut missing: Vec<CallId> = Vec::new();
    let mut unknown: Vec<CallId> = Vec::new();
    for call_id in &calls {
        match turn
            .base_outcomes
            .get(&(request.run_id.clone(), call_id.clone()))
        {
            None => missing.push(call_id.clone()),
            Some(outcome) => {
                if outcome.unknown {
                    unknown.push(call_id.clone());
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(error(
            KernelErrorCode::BarrierUnsatisfied,
            format!("missing or uncommitted results: {}", join_calls(&missing)),
        ));
    }
    if !unknown.is_empty() {
        // OutcomeUnknown blocks this Run even after OutcomeResolved: the
        // continuation requires an explicit new Run (3.4 predicate 5, 3.7).
        return Err(error(
            KernelErrorCode::BarrierNeedsReconciliation,
            format!(
                "unknown outcomes await reconciliation: {}",
                join_calls(&unknown)
            ),
        ));
    }
    check_local_evidence(turn, &request, &calls)?;
    let mut outcome_commit_seqs = Vec::new();
    let mut outcome_digests = Vec::new();
    outcome_commit_seqs.try_reserve(calls.len()).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "unable to allocate the barrier receipt",
        )
    })?;
    outcome_digests.try_reserve(calls.len()).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "unable to allocate the barrier receipt",
        )
    })?;
    for call_id in &calls {
        if let Some(outcome) = turn
            .base_outcomes
            .get(&(request.run_id.clone(), call_id.clone()))
        {
            outcome_commit_seqs.push((call_id.clone(), CommitSeq(outcome.commit_seq)));
            outcome_digests.push((call_id.clone(), outcome.result_digest.clone()));
        }
    }
    Ok(BarrierReceipt {
        turn_id: request.turn_id.clone(),
        run_id: request.run_id.clone(),
        reply_fact_id: request.reply_fact_id.clone(),
        revision: Revision(turn.revision),
        binding_digest: request.binding_digest.clone(),
        outcome_commit_seqs,
        outcome_digests,
    })
}

/// Resolves the reply slot set of the barrier request.
fn reply_calls(turn: &TurnState, request: &BarrierRequest) -> Result<Vec<CallId>, KernelError> {
    let Some(reply_fact_id) = &request.reply_fact_id else {
        // First model step of a new Run: no fabricated previous results.
        if turn.latest_reply.contains_key(&request.run_id) {
            return Err(error(
                KernelErrorCode::BarrierUnsatisfied,
                "the Run already has a committed reply; pass its fact id",
            ));
        }
        if !request.locally_returned.is_empty() {
            return Err(error(
                KernelErrorCode::BarrierUnsatisfied,
                "the first model step carries no local results",
            ));
        }
        return Ok(Vec::new());
    };
    let envelope = turn
        .facts
        .iter()
        .find(|envelope| &envelope.fact_id == reply_fact_id)
        .ok_or_else(|| {
            error(
                KernelErrorCode::BarrierUnsatisfied,
                "reply fact is not committed",
            )
        })?;
    if envelope.turn_id != request.turn_id || envelope.run_id != request.run_id {
        return Err(error(
            KernelErrorCode::BarrierUnsatisfied,
            "reply belongs to another Turn or Run",
        ));
    }
    let DurableFact::ModelResponseCommitted { calls, .. } = &envelope.fact else {
        return Err(error(
            KernelErrorCode::BarrierUnsatisfied,
            "reply fact is not a ModelResponseCommitted",
        ));
    };
    if turn.latest_reply.get(&request.run_id) != Some(reply_fact_id) {
        return Err(error(
            KernelErrorCode::BarrierUnsatisfied,
            "reply is not the latest committed reply of the Run",
        ));
    }
    Ok(calls.clone())
}

/// Compares locally_returned evidence item by item with the durable record.
fn check_local_evidence(
    turn: &TurnState,
    request: &BarrierRequest,
    calls: &[CallId],
) -> Result<(), KernelError> {
    if calls.is_empty() {
        if !request.locally_returned.is_empty() {
            return Err(error(
                KernelErrorCode::BarrierUnsatisfied,
                "local results without a committed reply",
            ));
        }
        return Ok(());
    }
    let mut by_call: HashMap<CallId, &LocalOutcomeEvidence> = HashMap::new();
    for item in &request.locally_returned {
        if !calls.contains(&item.call_id) {
            return Err(error(
                KernelErrorCode::BarrierUnsatisfied,
                "local result references a call outside the reply",
            ));
        }
        if by_call.insert(item.call_id.clone(), item).is_some() {
            return Err(error(
                KernelErrorCode::BarrierUnsatisfied,
                "duplicate local result for one call",
            ));
        }
    }
    for call_id in calls {
        let unsatisfied = |reason: &str| {
            error(
                KernelErrorCode::BarrierUnsatisfied,
                format!("call {}: {reason}", call_id.as_str()),
            )
        };
        let item = by_call
            .get(call_id)
            .ok_or_else(|| unsatisfied("no local evidence for a committed result"))?;
        let outcome = turn
            .base_outcomes
            .get(&(request.run_id.clone(), call_id.clone()))
            .ok_or_else(|| unsatisfied("result is not committed"))?;
        if item.result_digest != outcome.result_digest {
            return Err(unsatisfied(
                "local result digest differs from the durable one",
            ));
        }
        if item.permit_id != outcome.permit_id {
            return Err(unsatisfied(
                "permit evidence does not match the durable record",
            ));
        }
        let stored_receipt = turn
            .resolved
            .get(&outcome.fact_id)
            .map(|resolved| &resolved.receipt_digest);
        match (&item.receipt_digest, stored_receipt) {
            (Some(local), Some(stored)) if local == stored => {}
            (None, None) => {}
            (Some(_), None) => {
                return Err(unsatisfied("receipt evidence is not verifiable"));
            }
            _ => return Err(unsatisfied("receipt evidence does not match")),
        }
    }
    Ok(())
}

fn join_calls(calls: &[CallId]) -> String {
    calls
        .iter()
        .map(|call| call.as_str())
        .collect::<Vec<&str>>()
        .join(",")
}
