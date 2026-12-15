//! Atomic Turn write transactions: admit, resume, commit, gate and mirror.
//!
//! Every transaction follows storage_and_policy.md 3.1: validate the current
//! Run/fence/binding first, then the operation idempotency lookup, then
//! expected_revision for new operations, then the full predicate set, then
//! append facts and advance counters. Transactions operate on a cloned draft
//! of the Turn write domain and swap it in only after complete success, so a
//! failure never leaves a visible half batch (in-memory reference form of
//! "all or nothing").

use agent_core_spec::TurnId;
use agent_core_spec::agent_kernel::{
    AdmitRun, GrantMirrorReceipt, GrantMirrorWrite, PolicyDecision, ResumeRun, RunLease, RunState,
};
use agent_core_spec::agent_kernel::{
    ApprovalResolution, CallId, CommitFacts, CommitReceipt, CommitSeq, Digest, DurableFact,
    ExecutionGrant, ExecutionPermit, FactEnvelope, FactId, FactKind, FencingToken, GrantKind,
    GrantState, KernelError, KernelErrorCode, NewFact, OpenExecutionGate, OperationId, PermitId,
    Revision, RunId, Timestamp,
};
use chrono::Utc;

use super::state::{
    BaseOutcome, CallPhase, CallSlot, GrantMirror, MirrorDecision, OperationKind, OperationRecord,
    Receipt, RunRecord, SCHEMA_VERSION, StoreState, TurnState, check_id, check_schema, error,
    handle_of, increment, invalid, now_timestamp, parse_timestamp,
};
use crate::digest;

/// Validates the invariant fields of one kernel-constructed NewFact.
fn validate_new_fact(fact: &NewFact) -> Result<(), KernelError> {
    check_id(fact.fact_id.as_str())?;
    if fact.kind != fact.payload.kind() {
        return Err(invalid("fact kind does not match its payload"));
    }
    fact.payload_digest.validate()?;
    let computed = digest::fact_payload_digest(&fact.payload)?;
    if computed != fact.payload_digest {
        return Err(invalid("payload_digest does not match the payload"));
    }
    if fact.occurred_at.0.is_empty() {
        return Err(invalid("occurred_at is required"));
    }
    Ok(())
}

/// Rejects fact kinds that only store transactions may mint.
fn reject_store_owned(kind: FactKind) -> Result<(), KernelError> {
    match kind {
        FactKind::RunAdmitted
        | FactKind::RunResumed
        | FactKind::ExecutionPermitted
        | FactKind::GrantConsumed => Err(invalid("fact kind is minted only by store transactions")),
        _ => Ok(()),
    }
}

/// Mints a store-internal fact identity; unique across the whole store.
fn system_fact_id(state: &mut StoreState) -> Result<FactId, KernelError> {
    let number = increment(state.next_system_fact)?;
    state.next_system_fact = number;
    Ok(FactId::new(format!("sysfact-{number}")))
}

/// The call scope of a payload, when the fact is call-scoped.
fn payload_call_id(payload: &DurableFact) -> Option<CallId> {
    match payload {
        DurableFact::CallPrepared { call_id, .. }
        | DurableFact::PreparationDeferred { call_id, .. }
        | DurableFact::ToolOutcomeCommitted { call_id, .. } => Some(call_id.clone()),
        DurableFact::ApprovalPending { approval } => Some(approval.call_id.clone()),
        DurableFact::OutcomeResolved(resolved) => Some(resolved.call_id.clone()),
        DurableFact::ExecutionPermitted { permit } => Some(permit.call_id.clone()),
        _ => None,
    }
}

/// One validated fact ready to append inside a write transaction.
struct AppendedFact<'a> {
    turn_id: &'a TurnId,
    run_id: &'a RunId,
    call_id: Option<CallId>,
    operation_id: &'a OperationId,
    fact_id: FactId,
    occurred_at: Timestamp,
    payload: DurableFact,
    payload_digest: Digest,
}

/// Appends one validated fact, assigning the next contiguous Turn commit_seq.
fn append_fact(draft: &mut TurnState, fact: AppendedFact<'_>) -> Result<u64, KernelError> {
    let seq = increment(draft.last_commit_seq)?;
    if draft.fact_ids.contains(&fact.fact_id) {
        return Err(invalid("duplicate fact_id inside the Turn"));
    }
    draft.facts.try_reserve(1).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "unable to allocate the fact batch",
        )
    })?;
    draft.fact_ids.insert(fact.fact_id.clone());
    draft.facts.push(FactEnvelope {
        schema_version: SCHEMA_VERSION,
        fact_id: fact.fact_id,
        turn_id: fact.turn_id.clone(),
        run_id: fact.run_id.clone(),
        call_id: fact.call_id,
        commit_seq: CommitSeq(seq),
        operation_id: fact.operation_id.clone(),
        occurred_at: fact.occurred_at,
        payload_digest: fact.payload_digest,
        fact: fact.payload,
    });
    draft.last_commit_seq = seq;
    Ok(seq)
}

/// Applies the Call/Run/grant projections of one committed fact to the draft.
fn apply_projection(
    draft: &mut TurnState,
    run_id: &RunId,
    fact_id: &FactId,
    commit_seq: u64,
    payload: &DurableFact,
) -> Result<(), KernelError> {
    match payload {
        DurableFact::CallPrepared {
            call_id,
            args_digest,
            tool_binding_digest,
            ..
        } => {
            check_id(call_id.as_str())?;
            args_digest.validate()?;
            tool_binding_digest.validate()?;
            let slot = draft
                .calls
                .entry((run_id.clone(), call_id.clone()))
                .or_insert_with(CallSlot::new);
            if let Some(previous) = &slot.args_digest
                && previous != args_digest
            {
                return Err(invalid("call already prepared with different arguments"));
            }
            if let Some(previous) = &slot.tool_binding_digest
                && previous != tool_binding_digest
            {
                return Err(invalid(
                    "call already prepared with a different tool binding",
                ));
            }
            slot.args_digest = Some(args_digest.clone());
            slot.tool_binding_digest = Some(tool_binding_digest.clone());
        }
        DurableFact::ModelResponseCommitted {
            calls,
            tool_calls,
            usage,
            ..
        } => {
            let mut seen = std::collections::HashSet::new();
            for call_id in calls {
                check_id(call_id.as_str())?;
                if !seen.insert(call_id.clone()) {
                    return Err(invalid("duplicate call intent in one reply"));
                }
                draft
                    .calls
                    .entry((run_id.clone(), call_id.clone()))
                    .or_insert_with(CallSlot::new);
            }
            // Persisted full intents must match the call id set exactly.
            let intent_ids: std::collections::HashSet<CallId> = tool_calls
                .iter()
                .map(|intent| intent.call_id.clone())
                .collect();
            if intent_ids.len() != tool_calls.len() || intent_ids != seen {
                return Err(invalid(
                    "tool_calls intents do not match the reply call ids",
                ));
            }
            let reply_tokens = usage
                .input_tokens
                .checked_add(usage.output_tokens)
                .ok_or_else(|| {
                    error(KernelErrorCode::ResourceExhausted, "usage counter overflow")
                })?;
            let used = draft.used_tokens.entry(run_id.clone()).or_insert(0);
            *used = used.checked_add(reply_tokens).ok_or_else(|| {
                error(KernelErrorCode::ResourceExhausted, "usage counter overflow")
            })?;
            let count = draft.reply_count.entry(run_id.clone()).or_insert(0);
            *count = increment(*count)?;
            draft.latest_reply.insert(run_id.clone(), fact_id.clone());
        }
        DurableFact::ApprovalPending { approval } => {
            check_id(approval.call_id.as_str())?;
            check_id(approval.approval_id.as_str())?;
            if &approval.run_id != run_id {
                return Err(invalid("approval belongs to another Run"));
            }
            let slot = draft
                .calls
                .entry((run_id.clone(), approval.call_id.clone()))
                .or_insert_with(CallSlot::new);
            if let Some(previous) = &slot.approval_id
                && previous != &approval.approval_id
            {
                return Err(invalid("call already bound to another approval"));
            }
            slot.approval_id = Some(approval.approval_id.clone());
            if slot.phase == CallPhase::Prepared {
                slot.phase = CallPhase::WaitingApproval;
            }
        }
        DurableFact::ApprovalResolved {
            approval_id,
            resolution,
        } => {
            check_id(approval_id.as_str())?;
            let call_id = draft
                .calls
                .iter()
                .find(|((owner, _), slot)| {
                    owner == run_id && slot.approval_id.as_ref() == Some(approval_id)
                })
                .map(|((_, call_id), _)| call_id.clone())
                .ok_or_else(|| invalid("resolution references an unregistered approval"))?;
            match resolution {
                ApprovalResolution::Pending => {
                    if let Some(slot) = draft.calls.get_mut(&(run_id.clone(), call_id.clone()))
                        && slot.phase == CallPhase::Prepared
                    {
                        slot.phase = CallPhase::WaitingApproval;
                    }
                }
                ApprovalResolution::Approved(grant) => {
                    if grant.call_id != call_id || grant.run_id != *run_id {
                        return Err(invalid("approved grant belongs to another call"));
                    }
                    mirror_allow(draft, grant)?;
                }
                ApprovalResolution::Denied | ApprovalResolution::Cancelled => {
                    mirror_deny(draft, run_id, &call_id);
                }
                ApprovalResolution::Revoked => {
                    transition_active_grant(draft, run_id, &call_id, GrantState::Revoked);
                }
                ApprovalResolution::Expired => {
                    transition_active_grant(draft, run_id, &call_id, GrantState::Expired);
                }
            }
        }
        DurableFact::PreparationDeferred { call_id, .. } => {
            let call = draft
                .calls
                .get(&(run_id.clone(), call_id.clone()))
                .ok_or_else(|| invalid("deferred preparation references an unknown call"))?;
            if !matches!(
                call.phase,
                CallPhase::Prepared | CallPhase::Approved | CallPhase::WaitingApproval
            ) {
                return Err(invalid("only an unexecuted prepared call can be deferred"));
            }
            if let Some(run) = draft.runs.get_mut(run_id) {
                run.state = RunState::Suspended;
            }
        }
        DurableFact::WaitingExternal { approval_id } => {
            check_id(approval_id.as_str())?;
            if let Some(run) = draft.runs.get_mut(run_id)
                && run.terminal.is_none()
            {
                run.state = RunState::WaitingExternal;
            }
        }
        DurableFact::ToolOutcomeCommitted {
            call_id,
            permit_id,
            outcome,
            result_digest,
        } => {
            check_id(call_id.as_str())?;
            let slot = draft
                .calls
                .get(&(run_id.clone(), call_id.clone()))
                .ok_or_else(|| invalid("outcome references an unknown call"))?;
            if draft
                .base_outcomes
                .contains_key(&(run_id.clone(), call_id.clone()))
            {
                return Err(invalid("a call has at most one base ToolOutcome"));
            }
            result_digest.validate()?;
            let computed = digest::tool_outcome_digest(outcome)?;
            if &computed != result_digest {
                return Err(invalid("result_digest does not match the outcome"));
            }
            match (&slot.permit_id, permit_id) {
                (Some(gated), Some(claimed)) if gated == claimed => {}
                (None, None) => {}
                _ => return Err(invalid("outcome permit evidence does not match the gate")),
            }
            let unknown = matches!(
                outcome,
                agent_core_spec::agent_kernel::ToolOutcome::OutcomeUnknown(_)
            );
            if unknown && permit_id.is_none() {
                return Err(invalid("OutcomeUnknown requires a crossed gate"));
            }
            draft.base_outcomes.insert(
                (run_id.clone(), call_id.clone()),
                BaseOutcome {
                    fact_id: fact_id.clone(),
                    commit_seq,
                    result_digest: result_digest.clone(),
                    permit_id: permit_id.clone(),
                    unknown,
                },
            );
            if let Some(run) = draft.runs.get_mut(run_id)
                && run.terminal.is_none()
            {
                run.state = if unknown {
                    RunState::Reconciling
                } else if run.state == RunState::WaitingExternal {
                    RunState::Running
                } else {
                    run.state
                };
            }
        }
        DurableFact::OutcomeResolved(resolved) => {
            if &resolved.run_id != run_id {
                return Err(invalid("resolution belongs to another Run"));
            }
            check_id(resolved.receipt_id.as_str())?;
            check_id(resolved.resolution_operation_id.as_str())?;
            resolved.receipt_digest.validate()?;
            let source = draft
                .facts
                .iter()
                .find(|envelope| envelope.fact_id == resolved.source_fact_id)
                .ok_or_else(|| invalid("resolution source fact does not exist"))?;
            if &source.run_id != run_id {
                return Err(invalid("resolution source belongs to another Run"));
            }
            match &source.fact {
                DurableFact::ToolOutcomeCommitted {
                    call_id,
                    permit_id,
                    outcome,
                    ..
                } => {
                    if call_id != &resolved.call_id {
                        return Err(invalid("resolution call does not match the source"));
                    }
                    if !matches!(
                        outcome,
                        agent_core_spec::agent_kernel::ToolOutcome::OutcomeUnknown(_)
                    ) {
                        return Err(invalid("resolution source is not an OutcomeUnknown"));
                    }
                    if permit_id.as_ref() != Some(&resolved.permit_id) {
                        return Err(invalid("resolution permit does not match the source"));
                    }
                }
                _ => return Err(invalid("resolution source is not a ToolOutcome fact")),
            }
            if draft.resolved.contains_key(&resolved.source_fact_id) {
                return Err(invalid("conflicting resolution of one OutcomeUnknown"));
            }
            draft
                .resolved
                .insert(resolved.source_fact_id.clone(), resolved.clone());
        }
        DurableFact::CancelRequested { operation_id, .. } => {
            check_id(operation_id.as_str())?;
        }
        DurableFact::RunSuperseded { successor_run_id } => {
            check_id(successor_run_id.as_str())?;
        }
        DurableFact::RunTerminal { terminal } => {
            let run = draft
                .runs
                .get_mut(run_id)
                .ok_or_else(|| error(KernelErrorCode::RunNotFound, "run does not exist"))?;
            if run.terminal.is_some() {
                return Err(invalid("a Run has at most one terminal fact"));
            }
            run.terminal = Some(*terminal);
            run.state = RunState::Terminated(*terminal);
        }
        DurableFact::RunAdmitted { .. }
        | DurableFact::RunResumed { .. }
        | DurableFact::ExecutionPermitted { .. }
        | DurableFact::GrantConsumed { .. } => {
            return Err(invalid("fact kind is minted only by store transactions"));
        }
    }
    Ok(())
}

/// Mirrors an Allow decision; only Once grants with complete bindings become
/// Active. Terminal mirrors are never revived and Consumed history is kept.
fn mirror_allow(draft: &mut TurnState, grant: &ExecutionGrant) -> Result<bool, KernelError> {
    let run = draft
        .runs
        .get(&grant.run_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "grant run does not exist"))?;
    if grant.turn_id != run_binding_turn(draft, &grant.run_id)? {
        return Err(error(
            KernelErrorCode::GrantNotFound,
            "grant belongs to another Turn",
        ));
    }
    let slot = draft
        .calls
        .get(&(grant.run_id.clone(), grant.call_id.clone()))
        .ok_or_else(|| invalid("grant call is not prepared"))?;
    if grant.subject_digest != run.binding.subject_digest {
        return Err(error(
            KernelErrorCode::SubjectChanged,
            "grant subject drifted",
        ));
    }
    if grant.policy_generation != run.binding.policy_generation {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "policy generation drifted",
        ));
    }
    if grant.permission_boundary_digest != run.binding.permission_boundary_digest {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "permission boundary drifted",
        ));
    }
    if let Some(args) = &slot.args_digest
        && grant.args_digest != *args
    {
        return Err(error(
            KernelErrorCode::ArgumentsChanged,
            "grant arguments drifted",
        ));
    }
    if let Some(binding) = &slot.tool_binding_digest
        && grant.tool_binding_digest != *binding
    {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "grant tool binding drifted",
        ));
    }
    if let Some(existing) = draft.grants.get(&grant.grant_id) {
        if existing.grant.turn_id != grant.turn_id
            || existing.grant.run_id != grant.run_id
            || existing.grant.call_id != grant.call_id
        {
            return Err(error(
                KernelErrorCode::GrantNotFound,
                "grant ownership drifted",
            ));
        }
        match existing.state {
            Some(GrantState::Consumed) => {
                return if existing.grant == *grant && existing.decision == MirrorDecision::Allow {
                    Ok(false)
                } else {
                    Err(error(
                        KernelErrorCode::GrantConsumed,
                        "consumed grant is irreversible",
                    ))
                };
            }
            Some(GrantState::Revoked) | Some(GrantState::Superseded) => {
                return Err(error(
                    KernelErrorCode::GrantRevoked,
                    "revoked grant cannot be revived",
                ));
            }
            Some(GrantState::Expired) => {
                return Err(error(
                    KernelErrorCode::GrantExpired,
                    "expired grant cannot be revived",
                ));
            }
            Some(GrantState::Active) | None => {
                if existing.grant == *grant && existing.decision == MirrorDecision::Allow {
                    return Ok(false);
                }
                if existing.decision != MirrorDecision::Allow {
                    return Err(error(
                        KernelErrorCode::GrantRevoked,
                        "a non-Allow decision cannot be revived by a late Allow",
                    ));
                }
                return Err(error(
                    KernelErrorCode::IdempotencyConflict,
                    "same grant mirrored with different content",
                ));
            }
        }
    }
    // At most one Active executable grant per call: supersede older ones.
    for mirror in draft.grants.values_mut() {
        if mirror.grant.run_id == grant.run_id
            && mirror.grant.call_id == grant.call_id
            && mirror.grant.grant_id != grant.grant_id
            && mirror.state == Some(GrantState::Active)
        {
            mirror.state = Some(GrantState::Superseded);
        }
    }
    let state = match grant.kind {
        GrantKind::Once => Some(GrantState::Active),
        GrantKind::Always => None,
    };
    draft.grants.insert(
        grant.grant_id.clone(),
        GrantMirror {
            grant: grant.clone(),
            decision: MirrorDecision::Allow,
            state,
        },
    );
    if grant.kind == GrantKind::Once
        && let Some(slot) = draft
            .calls
            .get_mut(&(grant.run_id.clone(), grant.call_id.clone()))
        && slot.phase != CallPhase::Gated
    {
        slot.phase = CallPhase::Approved;
    }
    Ok(true)
}

/// The Turn owning a Run inside this write domain.
fn run_binding_turn(draft: &TurnState, _run_id: &RunId) -> Result<TurnId, KernelError> {
    draft
        .facts
        .first()
        .map(|envelope| envelope.turn_id.clone())
        .ok_or_else(|| invalid("turn has no committed identity"))
}

/// Mirrors a Deny decision: no Active grant may survive for the call.
fn mirror_deny(draft: &mut TurnState, run_id: &RunId, call_id: &CallId) -> bool {
    let mut changed = false;
    if let Some(slot) = draft.calls.get_mut(&(run_id.clone(), call_id.clone()))
        && slot.phase != CallPhase::Denied
        && slot.phase != CallPhase::Gated
    {
        slot.phase = CallPhase::Denied;
        changed = true;
    }
    for mirror in draft.grants.values_mut() {
        if &mirror.grant.run_id == run_id
            && &mirror.grant.call_id == call_id
            && mirror.state == Some(GrantState::Active)
        {
            mirror.state = Some(GrantState::Superseded);
            changed = true;
        }
    }
    changed
}

/// Mirrors a Pending decision; an unclaimed Active grant fails closed.
fn mirror_pending(
    draft: &mut TurnState,
    run_id: &RunId,
    call_id: &CallId,
    approval_id: &agent_core_spec::ApprovalId,
) -> bool {
    let mut changed = false;
    if let Some(slot) = draft.calls.get_mut(&(run_id.clone(), call_id.clone())) {
        if slot.approval_id.as_ref() != Some(approval_id) {
            slot.approval_id = Some(approval_id.clone());
            changed = true;
        }
        if slot.phase == CallPhase::Prepared {
            slot.phase = CallPhase::WaitingApproval;
            changed = true;
        }
    }
    for mirror in draft.grants.values_mut() {
        if &mirror.grant.run_id == run_id
            && &mirror.grant.call_id == call_id
            && mirror.state == Some(GrantState::Active)
        {
            mirror.state = Some(GrantState::Superseded);
            changed = true;
        }
    }
    changed
}

/// Tightens an unclaimed Active grant to Revoked/Expired; Consumed stays.
fn transition_active_grant(
    draft: &mut TurnState,
    run_id: &RunId,
    call_id: &CallId,
    target: GrantState,
) -> bool {
    let mut changed = false;
    for mirror in draft.grants.values_mut() {
        if &mirror.grant.run_id == run_id
            && &mirror.grant.call_id == call_id
            && mirror.state == Some(GrantState::Active)
        {
            mirror.state = Some(target);
            changed = true;
        }
    }
    changed
}

/// Digest of the mirrored decision state of one call after a mirror write.
fn mirror_digest_of(
    draft: &TurnState,
    run_id: &RunId,
    call_id: &CallId,
    decision: MirrorDecision,
) -> Result<Digest, KernelError> {
    // Deterministic choice when a call carries superseded history: the
    // executable (Active/Consumed) mirror wins, ties break by grant_id.
    let mut candidates: Vec<&GrantMirror> = draft
        .grants
        .values()
        .filter(|mirror| &mirror.grant.run_id == run_id && &mirror.grant.call_id == call_id)
        .collect();
    candidates.sort_by(|left, right| {
        let rank = |mirror: &GrantMirror| match mirror.state {
            Some(GrantState::Active) => 0,
            Some(GrantState::Consumed) => 1,
            _ => 2,
        };
        rank(left).cmp(&rank(right)).then_with(|| {
            left.grant
                .grant_id
                .as_str()
                .cmp(right.grant.grant_id.as_str())
        })
    });
    let mirror = candidates.first().copied();
    let phase = draft
        .calls
        .get(&(run_id.clone(), call_id.clone()))
        .map(|slot| match slot.phase {
            CallPhase::Prepared => "prepared",
            CallPhase::WaitingApproval => "waiting_approval",
            CallPhase::Approved => "approved",
            CallPhase::Denied => "denied",
            CallPhase::Gated => "gated",
        });
    let value = serde_json::json!({
        "decision": decision.label(),
        "grant": mirror.map(|mirror| &mirror.grant),
        "state": mirror.and_then(|mirror| mirror.state),
        "phase": phase,
    });
    // Mirror state projection has no DTO schema_version; candidate default 1.
    digest::domain_digest(
        digest::GRANT_MIRROR_DOMAIN,
        digest::CANDIDATE_SCHEMA_VERSION,
        &value,
    )
}

/// admit: create the execution attempt and issue its fence (3.2).
pub(crate) fn admit(state: &mut StoreState, request: AdmitRun) -> Result<RunLease, KernelError> {
    check_schema(request.schema_version)?;
    check_id(request.turn_id.as_str())?;
    check_id(request.run_id.as_str())?;
    check_id(request.operation_id.as_str())?;
    request.binding.validate()?;
    request.request_digest.validate()?;
    if let Some(input) = &request.confirmed_input {
        input.validate()?;
    }
    for fact in &request.initial_facts {
        validate_new_fact(fact)?;
        reject_store_owned(fact.kind)?;
        if fact.kind == FactKind::RunTerminal {
            return Err(invalid("a Run cannot terminate at admission"));
        }
    }
    let mut draft = match state.turns.get(&request.turn_id) {
        None => {
            if request.expected_revision.is_some() {
                return Err(invalid("expected_revision requires an existing Turn"));
            }
            TurnState::default()
        }
        Some(existing) => {
            // Idempotent replay precedes revision checks; the original lease
            // is returned without creating a second Run.
            if let Some(operation) = existing.operations.get(&request.operation_id) {
                let mut receipt =
                    replay_lease(operation, OperationKind::Admit, &request.request_digest)?;
                receipt.admission_replayed = true;
                return Ok(receipt);
            }
            let Some(expected) = request.expected_revision else {
                return Err(error(
                    KernelErrorCode::RevisionConflict,
                    "an existing Turn requires expected_revision",
                ));
            };
            if existing.revision != expected.0 {
                return Err(error(
                    KernelErrorCode::RevisionConflict,
                    "turn revision drifted",
                ));
            }
            if let Some(current) = &existing.current_run_id {
                let run = existing.runs.get(current).ok_or_else(|| {
                    error(KernelErrorCode::Internal, "current run pointer is broken")
                })?;
                if run.terminal.is_none() {
                    return Err(invalid(
                        "the current Run must be terminated before admitting a successor",
                    ));
                }
            }
            existing.clone()
        }
    };
    if draft.runs.contains_key(&request.run_id) {
        return Err(invalid("run_id already exists inside this Turn"));
    }
    let fence = increment(draft.last_issued_fence)?;
    let new_revision = increment(draft.revision)?;
    let binding_digest = digest::run_binding_digest(&request.binding)?;
    let admitted = DurableFact::RunAdmitted {
        binding: request.binding.clone(),
        input: request.input.clone(),
        confirmed_input: request.confirmed_input.clone(),
    };
    let admitted_digest = digest::fact_payload_digest(&admitted)?;
    append_fact(
        &mut draft,
        AppendedFact {
            turn_id: &request.turn_id,
            run_id: &request.run_id,
            call_id: None,
            operation_id: &request.operation_id,
            fact_id: system_fact_id(state)?,
            occurred_at: now_timestamp(),
            payload: admitted,
            payload_digest: admitted_digest,
        },
    )?;
    for fact in &request.initial_facts {
        let seq = append_fact(
            &mut draft,
            AppendedFact {
                turn_id: &request.turn_id,
                run_id: &request.run_id,
                call_id: payload_call_id(&fact.payload),
                operation_id: &request.operation_id,
                fact_id: fact.fact_id.clone(),
                occurred_at: fact.occurred_at.clone(),
                payload: fact.payload.clone(),
                payload_digest: fact.payload_digest.clone(),
            },
        )?;
        apply_projection(
            &mut draft,
            &request.run_id,
            &fact.fact_id,
            seq,
            &fact.payload,
        )?;
    }
    draft.revision = new_revision;
    draft.last_issued_fence = fence;
    draft.current_run_id = Some(request.run_id.clone());
    draft.runs.insert(
        request.run_id.clone(),
        RunRecord {
            binding: request.binding.clone(),
            binding_digest,
            fence,
            admitted_revision: new_revision,
            state: RunState::Admitted,
            terminal: None,
        },
    );
    let admitted_run = draft
        .runs
        .get(&request.run_id)
        .ok_or_else(|| error(KernelErrorCode::Internal, "admitted run record disappeared"))?;
    let lease = RunLease {
        admission_replayed: false,
        handle: handle_of(&request.turn_id, admitted_run, &request.run_id),
        fencing_token: FencingToken(fence),
        binding: request.binding.clone(),
    };
    draft.operations.insert(
        request.operation_id.clone(),
        OperationRecord {
            kind: OperationKind::Admit,
            request_digest: request.request_digest.clone(),
            receipt: Receipt::Lease(lease.clone()),
        },
    );
    state.turns.insert(request.turn_id.clone(), draft);
    Ok(lease)
}

/// Returns the original lease of an idempotent admit/resume replay.
fn replay_lease(
    operation: &OperationRecord,
    kind: OperationKind,
    request_digest: &Digest,
) -> Result<RunLease, KernelError> {
    if operation.kind != kind || &operation.request_digest != request_digest {
        return Err(error(
            KernelErrorCode::IdempotencyConflict,
            "operation key reused with different content",
        ));
    }
    match &operation.receipt {
        Receipt::Lease(lease) => Ok(lease.clone()),
        _ => Err(error(
            KernelErrorCode::Internal,
            "operation receipt category is broken",
        )),
    }
}

/// resume: reissue a larger fence and invalidate the old one (3.3).
pub(crate) fn resume(state: &mut StoreState, request: ResumeRun) -> Result<RunLease, KernelError> {
    check_schema(request.schema_version)?;
    check_id(request.turn_id.as_str())?;
    check_id(request.run_id.as_str())?;
    check_id(request.operation_id.as_str())?;
    request.binding_digest.validate()?;
    request.subject_digest.validate()?;
    request.request_digest.validate()?;
    let existing = state
        .turns
        .get(&request.turn_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "turn does not exist"))?;
    let mut draft = existing.clone();
    let run = draft
        .runs
        .get(&request.run_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "run does not exist"))?
        .clone();
    if run.terminal.is_some() {
        return Err(error(
            KernelErrorCode::RunTerminated,
            "a terminated Run is never taken over again",
        ));
    }
    if let Some(operation) = draft.operations.get(&request.operation_id) {
        if operation.kind != OperationKind::Resume
            || operation.request_digest != request.request_digest
        {
            return Err(error(
                KernelErrorCode::IdempotencyConflict,
                "operation key reused with different content",
            ));
        }
        let lease = match &operation.receipt {
            Receipt::Lease(lease) => lease.clone(),
            _ => {
                return Err(error(
                    KernelErrorCode::Internal,
                    "operation receipt category is broken",
                ));
            }
        };
        if lease.fencing_token.0 != run.fence {
            return Err(error(
                KernelErrorCode::StaleRun,
                "a later takeover already advanced the fence",
            ));
        }
        return Ok(lease);
    }
    if draft.revision != request.expected_revision.0 {
        return Err(error(
            KernelErrorCode::RevisionConflict,
            "turn revision drifted",
        ));
    }
    if run.binding_digest != request.binding_digest {
        return Err(error(
            KernelErrorCode::RunBindingChanged,
            "run binding drifted",
        ));
    }
    if run.binding.subject_digest != request.subject_digest {
        return Err(error(KernelErrorCode::SubjectChanged, "subject drifted"));
    }
    let fence = increment(draft.last_issued_fence)?;
    let new_revision = increment(draft.revision)?;
    let resumed = DurableFact::RunResumed {
        fencing_token: FencingToken(fence),
        source_revision: request.expected_revision,
    };
    let resumed_digest = digest::fact_payload_digest(&resumed)?;
    append_fact(
        &mut draft,
        AppendedFact {
            turn_id: &request.turn_id,
            run_id: &request.run_id,
            call_id: None,
            operation_id: &request.operation_id,
            fact_id: system_fact_id(state)?,
            occurred_at: now_timestamp(),
            payload: resumed,
            payload_digest: resumed_digest,
        },
    )?;
    draft.revision = new_revision;
    draft.last_issued_fence = fence;
    if let Some(run) = draft.runs.get_mut(&request.run_id) {
        run.fence = fence;
        run.state = RunState::Recovering;
    }
    let run = draft
        .runs
        .get(&request.run_id)
        .ok_or_else(|| error(KernelErrorCode::Internal, "run record disappeared"))?;
    let lease = RunLease {
        admission_replayed: false,
        handle: handle_of(&request.turn_id, run, &request.run_id),
        fencing_token: FencingToken(fence),
        binding: run.binding.clone(),
    };
    draft.operations.insert(
        request.operation_id.clone(),
        OperationRecord {
            kind: OperationKind::Resume,
            request_digest: request.request_digest.clone(),
            receipt: Receipt::Lease(lease.clone()),
        },
    );
    state.turns.insert(request.turn_id.clone(), draft);
    Ok(lease)
}

/// commit: atomically append one fact batch; revision advances once (3.4).
pub(crate) fn commit(
    state: &mut StoreState,
    request: CommitFacts,
) -> Result<CommitReceipt, KernelError> {
    check_schema(request.schema_version)?;
    check_id(request.turn_id.as_str())?;
    check_id(request.run_id.as_str())?;
    check_id(request.operation_id.as_str())?;
    request.binding_digest.validate()?;
    request.request_digest.validate()?;
    if request.facts.is_empty() {
        return Err(invalid("a commit batch must contain at least one fact"));
    }
    for fact in &request.facts {
        validate_new_fact(fact)?;
        reject_store_owned(fact.kind)?;
    }
    let existing = state
        .turns
        .get(&request.turn_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "turn does not exist"))?;
    let mut draft = existing.clone();
    // Current Run, fence and binding are checked before the operation lookup:
    // an old fence is StaleRun even when it replays a successful operation_id.
    if draft.current_run_id.as_ref() != Some(&request.run_id) {
        return Err(error(
            KernelErrorCode::StaleRun,
            "run is not the current writer",
        ));
    }
    let run = draft
        .runs
        .get(&request.run_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "run does not exist"))?
        .clone();
    if run.fence != request.fencing_token.0 {
        return Err(error(KernelErrorCode::StaleRun, "fencing token is stale"));
    }
    if run.binding_digest != request.binding_digest {
        return Err(error(
            KernelErrorCode::RunBindingChanged,
            "run binding drifted",
        ));
    }
    if let Some(operation) = draft.operations.get(&request.operation_id) {
        if operation.kind != OperationKind::Commit
            || operation.request_digest != request.request_digest
        {
            return Err(error(
                KernelErrorCode::IdempotencyConflict,
                "operation key reused with different content",
            ));
        }
        return match &operation.receipt {
            Receipt::Commit(receipt) => Ok(receipt.clone()),
            _ => Err(error(
                KernelErrorCode::Internal,
                "operation receipt category is broken",
            )),
        };
    }
    if run.terminal.is_some() {
        return Err(error(
            KernelErrorCode::RunTerminated,
            "a terminated Run accepts no new facts",
        ));
    }
    if draft.revision != request.expected_revision.0 {
        return Err(error(
            KernelErrorCode::RevisionConflict,
            "turn revision drifted",
        ));
    }
    let first_commit_seq = increment(draft.last_commit_seq)?;
    draft.facts.try_reserve(request.facts.len()).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "unable to allocate the fact batch",
        )
    })?;
    let mut fact_ids = Vec::new();
    fact_ids.try_reserve(request.facts.len()).map_err(|_| {
        error(
            KernelErrorCode::ResourceExhausted,
            "unable to allocate the receipt",
        )
    })?;
    for fact in &request.facts {
        let seq = append_fact(
            &mut draft,
            AppendedFact {
                turn_id: &request.turn_id,
                run_id: &request.run_id,
                call_id: payload_call_id(&fact.payload),
                operation_id: &request.operation_id,
                fact_id: fact.fact_id.clone(),
                occurred_at: fact.occurred_at.clone(),
                payload: fact.payload.clone(),
                payload_digest: fact.payload_digest.clone(),
            },
        )?;
        apply_projection(
            &mut draft,
            &request.run_id,
            &fact.fact_id,
            seq,
            &fact.payload,
        )?;
        fact_ids.push(fact.fact_id.clone());
    }
    let new_revision = increment(draft.revision)?;
    draft.revision = new_revision;
    if let Some(run) = draft.runs.get_mut(&request.run_id)
        && run.terminal.is_none()
        && matches!(run.state, RunState::Admitted | RunState::Recovering)
    {
        run.state = RunState::Running;
    }
    let receipt = CommitReceipt {
        operation_id: request.operation_id.clone(),
        turn_id: request.turn_id.clone(),
        run_id: request.run_id.clone(),
        committed_revision: Revision(new_revision),
        first_commit_seq: CommitSeq(first_commit_seq),
        last_commit_seq: CommitSeq(draft.last_commit_seq),
        fact_ids,
    };
    draft.operations.insert(
        request.operation_id.clone(),
        OperationRecord {
            kind: OperationKind::Commit,
            request_digest: request.request_digest.clone(),
            receipt: Receipt::Commit(receipt.clone()),
        },
    );
    state.turns.insert(request.turn_id.clone(), draft);
    Ok(receipt)
}

/// open_execution_gate: the only permit consumption point (3.6 / 3.2 gate).
pub(crate) fn open_gate(
    state: &mut StoreState,
    request: OpenExecutionGate,
) -> Result<ExecutionPermit, KernelError> {
    check_schema(request.schema_version)?;
    check_id(request.turn_id.as_str())?;
    check_id(request.run_id.as_str())?;
    check_id(request.call_id.as_str())?;
    check_id(request.grant_id.as_str())?;
    check_id(request.operation_id.as_str())?;
    for digest in [
        &request.subject_digest,
        &request.binding_digest,
        &request.args_digest,
        &request.tool_binding_digest,
        &request.permission_boundary_digest,
        &request.request_digest,
    ] {
        digest.validate()?;
    }
    let existing = state
        .turns
        .get(&request.turn_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "turn does not exist"))?;
    let mut draft = existing.clone();
    if draft.current_run_id.as_ref() != Some(&request.run_id) {
        return Err(error(
            KernelErrorCode::StaleRun,
            "run is not the current writer",
        ));
    }
    let run = draft
        .runs
        .get(&request.run_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "run does not exist"))?
        .clone();
    if run.terminal.is_some() {
        return Err(error(KernelErrorCode::RunTerminated, "run is terminated"));
    }
    if run.fence != request.fencing_token.0 {
        return Err(error(KernelErrorCode::StaleRun, "fencing token is stale"));
    }
    if run.binding_digest != request.binding_digest {
        return Err(error(
            KernelErrorCode::RunBindingChanged,
            "run binding drifted",
        ));
    }
    if run.binding.subject_digest != request.subject_digest {
        return Err(error(KernelErrorCode::SubjectChanged, "subject drifted"));
    }
    if let Some(operation) = draft.operations.get(&request.operation_id) {
        if operation.kind != OperationKind::Gate
            || operation.request_digest != request.request_digest
        {
            return Err(error(
                KernelErrorCode::IdempotencyConflict,
                "operation key reused with different content",
            ));
        }
        let permit = match &operation.receipt {
            Receipt::Gate(permit) => permit.clone(),
            _ => {
                return Err(error(
                    KernelErrorCode::Internal,
                    "operation receipt category is broken",
                ));
            }
        };
        // Gate receipt idempotency only re-reads under the original fence;
        // after a takeover the old permit is never execution eligibility.
        if permit.fencing_token != request.fencing_token {
            return Err(error(
                KernelErrorCode::GrantConsumed,
                "the gate was consumed under a previous fence",
            ));
        }
        return Ok(permit);
    }
    if draft.revision != request.expected_revision.0 {
        return Err(error(
            KernelErrorCode::RevisionConflict,
            "turn revision drifted",
        ));
    }
    let slot = draft
        .calls
        .get(&(request.run_id.clone(), request.call_id.clone()))
        .ok_or_else(|| error(KernelErrorCode::CallNotApproved, "call is not prepared"))?
        .clone();
    // A call that already crossed a gate can never open a second one, even
    // with a fresh Active grant: the loser of a grant race reads GrantConsumed.
    if slot.permit_id.is_some() {
        return Err(error(
            KernelErrorCode::GrantConsumed,
            "call already crossed a gate",
        ));
    }
    if slot.phase != CallPhase::Approved {
        return Err(error(
            KernelErrorCode::CallNotApproved,
            "call is not Approved",
        ));
    }
    if slot.args_digest.as_ref() != Some(&request.args_digest) {
        return Err(error(
            KernelErrorCode::ArgumentsChanged,
            "final arguments drifted",
        ));
    }
    if slot.tool_binding_digest.as_ref() != Some(&request.tool_binding_digest) {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "tool binding drifted",
        ));
    }
    let mirror = draft
        .grants
        .get(&request.grant_id)
        .ok_or_else(|| {
            error(
                KernelErrorCode::GrantNotFound,
                "grant mirror does not exist",
            )
        })?
        .clone();
    if mirror.grant.turn_id != request.turn_id
        || mirror.grant.run_id != request.run_id
        || mirror.grant.call_id != request.call_id
    {
        return Err(error(
            KernelErrorCode::GrantNotFound,
            "grant belongs to another scope",
        ));
    }
    if mirror.grant.kind != GrantKind::Once {
        return Err(error(
            KernelErrorCode::GrantNotEligible,
            "only Once grants open a gate",
        ));
    }
    match mirror.state {
        Some(GrantState::Active) => {}
        Some(GrantState::Consumed) => {
            return Err(error(
                KernelErrorCode::GrantConsumed,
                "grant already consumed",
            ));
        }
        Some(GrantState::Revoked) | Some(GrantState::Superseded) => {
            return Err(error(KernelErrorCode::GrantRevoked, "grant was revoked"));
        }
        Some(GrantState::Expired) => {
            return Err(error(KernelErrorCode::GrantExpired, "grant expired"));
        }
        None => {
            return Err(error(
                KernelErrorCode::GrantNotEligible,
                "grant is not executable",
            ));
        }
    }
    if let Some(expires_at) = &mirror.grant.expires_at
        && parse_timestamp(expires_at)? <= Utc::now()
    {
        return Err(error(
            KernelErrorCode::GrantExpired,
            "grant is past its expiry",
        ));
    }
    if mirror.grant.args_digest != request.args_digest {
        return Err(error(
            KernelErrorCode::ArgumentsChanged,
            "grant arguments drifted",
        ));
    }
    if mirror.grant.tool_binding_digest != request.tool_binding_digest {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "grant tool binding drifted",
        ));
    }
    if mirror.grant.subject_digest != request.subject_digest {
        return Err(error(
            KernelErrorCode::SubjectChanged,
            "grant subject drifted",
        ));
    }
    if mirror.grant.policy_generation != run.binding.policy_generation {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "policy generation drifted",
        ));
    }
    if mirror.grant.permission_boundary_digest != run.binding.permission_boundary_digest {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "permission boundary drifted",
        ));
    }
    if request.permission_boundary_digest != run.binding.permission_boundary_digest {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "request boundary drifted",
        ));
    }
    // Reserve two contiguous commit sequences; the whole gate batch advances
    // the revision exactly once.
    let grant_seq = increment(draft.last_commit_seq)?;
    let permit_seq = increment(grant_seq)?;
    let new_revision = increment(draft.revision)?;
    let permit_number = increment(state.next_permit)?;
    state.next_permit = permit_number;
    let permit_id = PermitId::new(format!("permit-{permit_number}"));
    let permit = ExecutionPermit {
        schema_version: SCHEMA_VERSION,
        permit_id: permit_id.clone(),
        grant_id: request.grant_id.clone(),
        subject_digest: request.subject_digest.clone(),
        run_id: request.run_id.clone(),
        turn_id: request.turn_id.clone(),
        call_id: request.call_id.clone(),
        fencing_token: request.fencing_token,
        gate_revision: Revision(new_revision),
        gate_commit_seq: CommitSeq(permit_seq),
        args_digest: request.args_digest.clone(),
        tool_binding_digest: request.tool_binding_digest.clone(),
        permission_boundary_digest: request.permission_boundary_digest.clone(),
        gate_operation_id: request.operation_id.clone(),
    };
    let consumed = DurableFact::GrantConsumed {
        grant_id: request.grant_id.clone(),
        permit_id: permit_id.clone(),
    };
    let consumed_digest = digest::fact_payload_digest(&consumed)?;
    append_fact(
        &mut draft,
        AppendedFact {
            turn_id: &request.turn_id,
            run_id: &request.run_id,
            call_id: Some(request.call_id.clone()),
            operation_id: &request.operation_id,
            fact_id: system_fact_id(state)?,
            occurred_at: now_timestamp(),
            payload: consumed,
            payload_digest: consumed_digest,
        },
    )?;
    let permitted = DurableFact::ExecutionPermitted {
        permit: permit.clone(),
    };
    let permitted_digest = digest::fact_payload_digest(&permitted)?;
    append_fact(
        &mut draft,
        AppendedFact {
            turn_id: &request.turn_id,
            run_id: &request.run_id,
            call_id: Some(request.call_id.clone()),
            operation_id: &request.operation_id,
            fact_id: system_fact_id(state)?,
            occurred_at: now_timestamp(),
            payload: permitted,
            payload_digest: permitted_digest,
        },
    )?;
    if let Some(mirror) = draft.grants.get_mut(&request.grant_id) {
        mirror.state = Some(GrantState::Consumed);
    }
    if let Some(slot) = draft
        .calls
        .get_mut(&(request.run_id.clone(), request.call_id.clone()))
    {
        slot.phase = CallPhase::Gated;
        slot.permit_id = Some(permit_id);
    }
    draft.revision = new_revision;
    draft.operations.insert(
        request.operation_id.clone(),
        OperationRecord {
            kind: OperationKind::Gate,
            request_digest: request.request_digest.clone(),
            receipt: Receipt::Gate(permit.clone()),
        },
    );
    state.turns.insert(request.turn_id.clone(), draft);
    Ok(permit)
}

/// apply: restricted grant-mirror write (storage_and_policy.md 3.5).
pub(crate) fn apply_mirror(
    state: &mut StoreState,
    request: GrantMirrorWrite,
) -> Result<GrantMirrorReceipt, KernelError> {
    let decision_request = &request.decision_request;
    check_id(decision_request.turn_id.as_str())?;
    check_id(decision_request.run_id.as_str())?;
    check_id(decision_request.call_id.as_str())?;
    check_id(request.operation_id.as_str())?;
    request.request_digest.validate()?;
    for digest in [
        &decision_request.subject_digest,
        &decision_request.args_digest,
        &decision_request.tool_binding_digest,
        &decision_request.permission_boundary_digest,
    ] {
        digest.validate()?;
    }
    let existing = state
        .turns
        .get(&decision_request.turn_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "turn does not exist"))?;
    let mut draft = existing.clone();
    // Late answers of an old Run are StaleRun before any receipt lookup.
    if draft.current_run_id.as_ref() != Some(&decision_request.run_id) {
        return Err(error(
            KernelErrorCode::StaleRun,
            "decision belongs to an old Run",
        ));
    }
    let run = draft
        .runs
        .get(&decision_request.run_id)
        .ok_or_else(|| error(KernelErrorCode::RunNotFound, "run does not exist"))?
        .clone();
    if run.terminal.is_some() {
        return Err(error(KernelErrorCode::RunTerminated, "run is terminated"));
    }
    let slot = draft
        .calls
        .get(&(
            decision_request.run_id.clone(),
            decision_request.call_id.clone(),
        ))
        .ok_or_else(|| invalid("decision call is not prepared"))?
        .clone();
    if decision_request.subject_digest != run.binding.subject_digest {
        return Err(error(
            KernelErrorCode::SubjectChanged,
            "decision subject drifted",
        ));
    }
    if decision_request.policy_generation != run.binding.policy_generation {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "policy generation drifted",
        ));
    }
    if decision_request.permission_boundary_digest != run.binding.permission_boundary_digest {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "permission boundary drifted",
        ));
    }
    if slot.args_digest.as_ref() != Some(&decision_request.args_digest) {
        return Err(error(
            KernelErrorCode::ArgumentsChanged,
            "decision arguments drifted",
        ));
    }
    if slot.tool_binding_digest.as_ref() != Some(&decision_request.tool_binding_digest) {
        return Err(error(
            KernelErrorCode::BindingChanged,
            "decision tool binding drifted",
        ));
    }
    if let Some(operation) = draft.operations.get(&request.operation_id) {
        if operation.kind != OperationKind::Mirror
            || operation.request_digest != request.request_digest
        {
            return Err(error(
                KernelErrorCode::IdempotencyConflict,
                "operation key reused with different content",
            ));
        }
        return match &operation.receipt {
            Receipt::Mirror(receipt) => Ok(receipt.clone()),
            _ => Err(error(
                KernelErrorCode::Internal,
                "operation receipt category is broken",
            )),
        };
    }
    let (changed, decision) = match &request.decision {
        PolicyDecision::Allow(grant) => {
            if grant.turn_id != decision_request.turn_id
                || grant.run_id != decision_request.run_id
                || grant.call_id != decision_request.call_id
            {
                return Err(error(
                    KernelErrorCode::GrantNotFound,
                    "grant scope mismatch",
                ));
            }
            if grant.subject_digest != decision_request.subject_digest {
                return Err(error(
                    KernelErrorCode::SubjectChanged,
                    "grant subject drifted",
                ));
            }
            if grant.args_digest != decision_request.args_digest {
                return Err(error(
                    KernelErrorCode::ArgumentsChanged,
                    "grant arguments drifted",
                ));
            }
            if grant.tool_binding_digest != decision_request.tool_binding_digest {
                return Err(error(
                    KernelErrorCode::BindingChanged,
                    "grant tool binding drifted",
                ));
            }
            (mirror_allow(&mut draft, grant)?, MirrorDecision::Allow)
        }
        PolicyDecision::Deny(_) => (
            mirror_deny(
                &mut draft,
                &decision_request.run_id,
                &decision_request.call_id,
            ),
            MirrorDecision::Deny,
        ),
        PolicyDecision::NeedApproval(approval) => {
            if approval.turn_id != decision_request.turn_id
                || approval.run_id != decision_request.run_id
                || approval.call_id != decision_request.call_id
            {
                return Err(invalid("approval scope mismatch"));
            }
            (
                mirror_pending(
                    &mut draft,
                    &decision_request.run_id,
                    &decision_request.call_id,
                    &approval.approval_id,
                ),
                MirrorDecision::Pending,
            )
        }
    };
    let turn_revision = if changed {
        let next = increment(draft.revision)?;
        draft.revision = next;
        next
    } else {
        draft.revision
    };
    let mirror_digest = mirror_digest_of(
        &draft,
        &decision_request.run_id,
        &decision_request.call_id,
        decision,
    )?;
    let receipt = GrantMirrorReceipt {
        operation_id: request.operation_id.clone(),
        turn_revision: Revision(turn_revision),
        mirror_digest,
    };
    draft.operations.insert(
        request.operation_id.clone(),
        OperationRecord {
            kind: OperationKind::Mirror,
            request_digest: request.request_digest.clone(),
            receipt: Receipt::Mirror(receipt.clone()),
        },
    );
    state.turns.insert(decision_request.turn_id.clone(), draft);
    Ok(receipt)
}
