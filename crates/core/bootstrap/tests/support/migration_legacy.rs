//! PR-8 只读导入测试夹具：构造的遗留状态（转录/Turn/检查点/副作用/审批）
//! 与内核已提交事实投影。全部为只读夹具，不驱动执行。
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use agent_runtime_contracts::ExternalInvocationKind;
use authorization_and_approval_contracts::StoredApprovalCheckpoint;
use codeagent_plugin_agent_kernel::digest;
use context_management_contracts::transcript::EntryRecord;
use core_bootstrap::host_adapter::IdentityMap;
use core_bootstrap::migration::{
    LegacyApprovalRecord, LegacyApprovalSource, LegacyApprovalState, LegacyEffectRecord,
    LegacyEffectSource, LegacyEffectState, LegacyFactReader, LegacySources, LegacyTranscriptSource,
    LegacyTurnRecord, LegacyTurnSource, MigrationCoordinator, MigrationError,
};
use core_contracts::agent_kernel::{
    ApprovalRef, ApprovalResolution, CallId, CommitSeq, Digest, DigestAlgorithm, DurableFact,
    ExecutionGrant, FactEnvelope, FactId, GrantId, GrantKind, OperationId, RunId,
    RunTerminal as KernelTerminal, Timestamp, ToolOutcome, ToolResultData,
};
use core_contracts::{ApprovalId, SessionId, TurnId, TurnState};
use serde_json::{Value, json};

/// 转录夹具：按修订增量只读返回。
pub struct FixtureTranscript(pub Mutex<Vec<EntryRecord>>);

impl LegacyTranscriptSource for FixtureTranscript {
    fn read_entries(
        &self,
        _session_id: &str,
        after_revision: Option<u64>,
        limit: u32,
    ) -> Result<Vec<EntryRecord>, MigrationError> {
        let entries = self
            .0
            .lock()
            .map_err(|_| MigrationError::SourceUnavailable("fixture lock poisoned".to_owned()))?;
        Ok(entries
            .iter()
            .filter(|entry| entry.revision > after_revision.unwrap_or(0))
            .take(limit as usize)
            .cloned()
            .collect())
    }
}

/// 始终失败的转录来源（负向控制）。
pub struct FailingTranscript;

impl LegacyTranscriptSource for FailingTranscript {
    fn read_entries(
        &self,
        _session_id: &str,
        _after_revision: Option<u64>,
        _limit: u32,
    ) -> Result<Vec<EntryRecord>, MigrationError> {
        Err(MigrationError::SourceUnavailable(
            "fixture transcript is unavailable".to_owned(),
        ))
    }
}

/// Turn 与检查点夹具。
pub struct FixtureTurns {
    pub turns: Mutex<Vec<LegacyTurnRecord>>,
    pub checkpoints: Mutex<Vec<StoredApprovalCheckpoint>>,
}

impl LegacyTurnSource for FixtureTurns {
    fn read_turns(&self, _session_id: &str) -> Result<Vec<LegacyTurnRecord>, MigrationError> {
        Ok(self
            .turns
            .lock()
            .map_err(|_| MigrationError::SourceUnavailable("fixture lock poisoned".to_owned()))?
            .clone())
    }

    fn read_checkpoints(
        &self,
        _session_id: &str,
    ) -> Result<Vec<StoredApprovalCheckpoint>, MigrationError> {
        // StoredApprovalCheckpoint 未实现 Clone：逐字段重建只读副本。
        Ok(self
            .checkpoints
            .lock()
            .map_err(|_| MigrationError::SourceUnavailable("fixture lock poisoned".to_owned()))?
            .iter()
            .map(|record| StoredApprovalCheckpoint {
                checkpoint_id: record.checkpoint_id.clone(),
                turn_id: record.turn_id.clone(),
                session_id: record.session_id.clone(),
                workspace_id: record.workspace_id.clone(),
                owner_id: record.owner_id.clone(),
                waiting_version: record.waiting_version,
                sealed_json: record.sealed_json.clone(),
            })
            .collect())
    }
}

/// 副作用夹具。
pub struct FixtureEffects(pub Mutex<Vec<LegacyEffectRecord>>);

impl LegacyEffectSource for FixtureEffects {
    fn read_effects(&self, _session_id: &str) -> Result<Vec<LegacyEffectRecord>, MigrationError> {
        Ok(self
            .0
            .lock()
            .map_err(|_| MigrationError::SourceUnavailable("fixture lock poisoned".to_owned()))?
            .clone())
    }
}

/// 审批夹具。
pub struct FixtureApprovals(pub Mutex<Vec<LegacyApprovalRecord>>);

impl LegacyApprovalSource for FixtureApprovals {
    fn read_approvals(
        &self,
        _session_id: &str,
    ) -> Result<Vec<LegacyApprovalRecord>, MigrationError> {
        Ok(self
            .0
            .lock()
            .map_err(|_| MigrationError::SourceUnavailable("fixture lock poisoned".to_owned()))?
            .clone())
    }
}

/// 四类夹具的共享集合：测试可经 Arc 变更来源，再重读验证增量/幂等/冲突。
pub struct Fixtures {
    pub transcript: Arc<FixtureTranscript>,
    pub turns: Arc<FixtureTurns>,
    pub effects: Arc<FixtureEffects>,
    pub approvals: Arc<FixtureApprovals>,
}

impl Fixtures {
    pub fn new() -> Self {
        Self {
            transcript: Arc::new(FixtureTranscript(Mutex::new(Vec::new()))),
            turns: Arc::new(FixtureTurns {
                turns: Mutex::new(Vec::new()),
                checkpoints: Mutex::new(Vec::new()),
            }),
            effects: Arc::new(FixtureEffects(Mutex::new(Vec::new()))),
            approvals: Arc::new(FixtureApprovals(Mutex::new(Vec::new()))),
        }
    }

    pub fn sources(&self) -> LegacySources {
        LegacySources {
            transcript: self.transcript.clone(),
            turns: self.turns.clone(),
            effects: self.effects.clone(),
            approvals: self.approvals.clone(),
        }
    }

    pub fn coordinator(&self) -> MigrationCoordinator {
        MigrationCoordinator::new(
            Arc::new(IdentityMap::new()),
            LegacyFactReader::new(self.sources()),
        )
    }
}

pub fn session() -> SessionId {
    SessionId::new("session-import")
}

pub fn hex(label: &str) -> String {
    digest::sha256_hex(label.as_bytes())
}

pub fn test_digest(label: &str) -> Digest {
    Digest::new(DigestAlgorithm::Sha256, hex(label)).expect("digest")
}

/// 一条文本消息转录条目。
pub fn message_entry(
    revision: u64,
    session: &str,
    role: &str,
    message_id: &str,
    prompt_id: Option<&str>,
    text: &str,
) -> EntryRecord {
    let entry = json!({
        "type": role,
        "sessionId": session,
        "uuid": format!("uuid-{revision}"),
        "timestamp": "2026-01-01T00:00:00Z",
        "promptId": prompt_id,
        "message": {
            "id": message_id,
            "content": [{"part_type": "text", "text": text}],
            "synthesized": false
        }
    });
    EntryRecord {
        revision,
        entry,
        operation_id: None,
        created_at: 1_700_000_000_000,
    }
}

/// 一条工具结果转录条目。
pub fn tool_result_entry(revision: u64, session: &str, call_id: &str) -> EntryRecord {
    let entry = json!({
        "type": "tool",
        "sessionId": session,
        "uuid": format!("uuid-{revision}"),
        "message": {
            "id": format!("m-tool-{revision}"),
            "content": [{"part_type": "tool_result", "tool_use_id": call_id, "content": {"ok": true}, "is_error": false}],
            "synthesized": false
        }
    });
    EntryRecord {
        revision,
        entry,
        operation_id: None,
        created_at: 0,
    }
}

pub fn turn_record(
    legacy_turn_id: &str,
    prompt_key: Option<&str>,
    state: TurnState,
    state_version: i64,
) -> LegacyTurnRecord {
    LegacyTurnRecord {
        legacy_turn_id: legacy_turn_id.to_owned(),
        legacy_run_id: Some(format!("v2-run-{legacy_turn_id}")),
        prompt_key: prompt_key.map(str::to_owned),
        state,
        state_version,
    }
}

/// 检查点封存形态。
pub enum Seal {
    Valid,
    Corrupt,
    VersionMismatch(i64),
}

pub fn checkpoint_record(
    turn_id: &str,
    session: &str,
    approval_id: &str,
    waiting_version: i64,
    call_id: &str,
    seal: Seal,
) -> StoredApprovalCheckpoint {
    let pause_version = match seal {
        Seal::VersionMismatch(version) => version,
        _ => waiting_version,
    };
    let sealed_json = match seal {
        Seal::Corrupt => "{not-valid-json".to_owned(),
        _ => json!({
            "approval_id": approval_id,
            "turn_id": turn_id,
            "session_id": session,
            "workspace_id": "ws-1",
            "subject_id": "subject-1",
            "pause_version": pause_version,
            "call": {"call_id": call_id, "operation": "SaveArtifact", "text": "argument-body"}
        })
        .to_string(),
    };
    StoredApprovalCheckpoint {
        checkpoint_id: format!("ckpt-{turn_id}-{waiting_version}"),
        turn_id: turn_id.to_owned(),
        session_id: session.to_owned(),
        workspace_id: "ws-1".to_owned(),
        owner_id: "subject-1".to_owned(),
        waiting_version,
        sealed_json,
    }
}

pub fn effect_record(
    invocation_id: &str,
    turn_id: &str,
    idempotency_key: &str,
    state: LegacyEffectState,
    reference_label: Option<&str>,
) -> LegacyEffectRecord {
    LegacyEffectRecord {
        invocation_id: invocation_id.to_owned(),
        legacy_turn_id: turn_id.to_owned(),
        idempotency_key: idempotency_key.to_owned(),
        request_digest: hex(&format!("request-{invocation_id}")),
        state_version: 3,
        kind: ExternalInvocationKind::Tool,
        plugin_id: "codeagent.tool.artifact".to_owned(),
        plugin_version: "0.1.0".to_owned(),
        state,
        reference_digest: reference_label.map(hex),
    }
}

pub fn approval_record(
    approval_id: &str,
    turn_id: &str,
    state: LegacyApprovalState,
) -> LegacyApprovalRecord {
    LegacyApprovalRecord {
        approval_id: approval_id.to_owned(),
        legacy_turn_id: turn_id.to_owned(),
        state,
        parameter_digest: hex(&format!("params-{approval_id}")),
        binding_digest: Some(hex(&format!("binding-{approval_id}"))),
    }
}

/// 内核事实信封（只读投影夹具）。
pub fn envelope(turn: &TurnId, run: &RunId, seq: u64, fact: DurableFact) -> FactEnvelope {
    FactEnvelope {
        schema_version: 1,
        fact_id: FactId::new(format!("fact-{seq}")),
        turn_id: turn.clone(),
        run_id: run.clone(),
        call_id: None,
        commit_seq: CommitSeq(seq),
        operation_id: OperationId::new(format!("op-{seq}")),
        occurred_at: Timestamp("2026-01-01T00:00:00.000Z".to_owned()),
        payload_digest: test_digest(&format!("payload-{seq}")),
        fact,
    }
}

pub fn approval_pending_fact(
    turn: &TurnId,
    run: &RunId,
    approval_id: &str,
    call_id: &str,
) -> DurableFact {
    DurableFact::ApprovalPending {
        approval: ApprovalRef {
            approval_id: ApprovalId::new(approval_id),
            turn_id: turn.clone(),
            run_id: run.clone(),
            call_id: CallId::new(call_id),
            args_digest: test_digest("args"),
            tool_binding_digest: test_digest("binding"),
            requested_at: Timestamp("2026-01-01T00:00:00.000Z".to_owned()),
        },
    }
}

pub fn approval_resolved_fact(approval_id: &str, resolution: ApprovalResolution) -> DurableFact {
    DurableFact::ApprovalResolved {
        approval_id: ApprovalId::new(approval_id),
        resolution,
    }
}

pub fn waiting_fact(approval_id: &str) -> DurableFact {
    DurableFact::WaitingExternal {
        approval_id: ApprovalId::new(approval_id),
    }
}

pub fn terminal_fact(terminal: KernelTerminal) -> DurableFact {
    DurableFact::RunTerminal { terminal }
}

pub fn outcome_fact(call_id: &str, result_digest: Digest) -> DurableFact {
    DurableFact::ToolOutcomeCommitted {
        call_id: CallId::new(call_id),
        permit_id: None,
        outcome: ToolOutcome::Succeeded(ToolResultData {
            content: json!({"ok": true}),
        }),
        result_digest,
    }
}

pub fn approved_resolution(turn: &TurnId, run: &RunId, call_id: &str) -> ApprovalResolution {
    ApprovalResolution::Approved(Box::new(ExecutionGrant {
        schema_version: 1,
        grant_id: GrantId::new("grant-1"),
        turn_id: turn.clone(),
        run_id: run.clone(),
        call_id: CallId::new(call_id),
        subject_digest: test_digest("subject"),
        args_digest: test_digest("args"),
        tool_binding_digest: test_digest("binding"),
        policy_generation: 1,
        permission_boundary_digest: test_digest("boundary"),
        kind: GrantKind::Once,
        issued_at: Timestamp("2026-01-01T00:00:00.000Z".to_owned()),
        expires_at: None,
    }))
}

/// 构造完整遗留夹具：3 条转录、1 个终态 Turn、1 个检查点、1 个已确认副作用、1 个已批准审批。
pub fn full_fixture() -> Fixtures {
    let fixtures = Fixtures::new();
    let session_id = session();
    let session_text = session_id.as_str();
    fixtures.transcript.0.lock().expect("lock").extend([
        message_entry(1, session_text, "user", "m-1", Some("prompt-1"), "hello"),
        message_entry(2, session_text, "assistant", "m-2", None, "world"),
        tool_result_entry(3, session_text, "call-1"),
    ]);
    fixtures.turns.turns.lock().expect("lock").push(turn_record(
        "turn-legacy-1",
        Some("prompt-1"),
        TurnState::Completed,
        3,
    ));
    fixtures
        .turns
        .checkpoints
        .lock()
        .expect("lock")
        .push(checkpoint_record(
            "turn-legacy-1",
            session_text,
            "approval-1",
            2,
            "call-1",
            Seal::Valid,
        ));
    fixtures.effects.0.lock().expect("lock").push(effect_record(
        "inv-1",
        "turn-legacy-1",
        "approval-1",
        LegacyEffectState::Confirmed,
        Some("reference-1"),
    ));
    fixtures
        .approvals
        .0
        .lock()
        .expect("lock")
        .push(approval_record(
            "approval-1",
            "turn-legacy-1",
            LegacyApprovalState::Approved,
        ));
    fixtures
}

/// 内核侧空快照。
pub fn empty_kernel() -> core_bootstrap::migration::KernelFactSnapshot {
    core_bootstrap::migration::KernelFactSnapshot::new()
}

/// 以指定事实构造内核快照（派生 Turn 与夹具 prompt-1 对齐）。
pub fn kernel_with(facts: Vec<DurableFact>) -> core_bootstrap::migration::KernelFactSnapshot {
    let turn = core_bootstrap::host_adapter::turn_id_for(&session(), "prompt-1").expect("turn");
    let run = RunId::new("run-kernel-1");
    let mut snapshot = core_bootstrap::migration::KernelFactSnapshot::new();
    let envelopes = facts
        .into_iter()
        .enumerate()
        .map(|(index, fact)| envelope(&turn, &run, (index as u64) + 1, fact))
        .collect();
    snapshot.insert(&turn, envelopes);
    snapshot
}

/// 报告序列化文本（用于断言不泄露正文）。
pub fn report_json(report: &core_bootstrap::migration::ImportReport) -> String {
    serde_json::to_string(report).expect("serialize report")
}

/// 内容块投影（规范化断言用）。
pub fn content_value(text: &str) -> Value {
    json!([{"part_type": "text", "text": text}])
}

/// 只读账本夹具：仅 reconcile_candidates 返回构造候选；任何写入口都被计数并拒绝，
/// 用于证明 EffectLedgerFactSource 只走只读扫描。
pub struct FixtureLedger {
    pub candidates: Vec<(String, String, String, String)>, // (invocation, turn, session, idempotency)
    pub scans: Arc<std::sync::atomic::AtomicUsize>,
    pub writes: Arc<std::sync::atomic::AtomicUsize>,
}

impl agent_runtime_contracts::EffectLedger for FixtureLedger {
    fn ensure_available(&self) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        Ok(())
    }

    fn admit(
        &self,
        _intent: agent_runtime_contracts::ExternalInvocationIntent<'_>,
        _target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
        _approval: &authorization_and_approval_contracts::ApprovalBindingRecord<'_>,
        _now: u64,
    ) -> Result<
        agent_runtime_contracts::InvocationAdmission,
        agent_runtime_contracts::EffectLedgerError,
    > {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(agent_runtime_contracts::EffectLedgerError::Unavailable)
    }

    fn replay(
        &self,
        _intent: agent_runtime_contracts::ExternalInvocationIntent<'_>,
        _target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
    ) -> Result<agent_runtime_contracts::EffectReplay, agent_runtime_contracts::EffectLedgerError>
    {
        // 读取器不持有原意图，不得调用 replay；调用即失败。
        Err(agent_runtime_contracts::EffectLedgerError::Unavailable)
    }

    fn mark_unpublished(
        &self,
        _intent: agent_runtime_contracts::ExternalInvocationIntent<'_>,
        _target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
    ) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(agent_runtime_contracts::EffectLedgerError::Unavailable)
    }

    fn confirm(
        &self,
        _intent: agent_runtime_contracts::ExternalInvocationIntent<'_>,
        _target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
        _reference: &str,
    ) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(agent_runtime_contracts::EffectLedgerError::Unavailable)
    }

    fn reconcile_candidates(
        &self,
        _kind: ExternalInvocationKind,
        _plugin_id: &str,
        _version: &str,
        _target: Option<agent_runtime_contracts::ExternalInvocationTarget<'_>>,
    ) -> Result<
        Vec<agent_runtime_contracts::ReconciliationCandidate>,
        agent_runtime_contracts::EffectLedgerError,
    > {
        self.scans.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self
            .candidates
            .iter()
            .map(|(invocation, turn, session, idempotency)| {
                agent_runtime_contracts::ReconciliationCandidate {
                    invocation_id: invocation.clone(),
                    turn_id: turn.clone(),
                    session_id: session.clone(),
                    state_version: 3,
                    request_digest: hex(&format!("request-{invocation}")),
                    idempotency_key: idempotency.clone(),
                    kind: ExternalInvocationKind::Tool,
                    plugin_id: "codeagent.tool.artifact".to_owned(),
                    plugin_version: "0.1.0".to_owned(),
                }
            })
            .collect())
    }

    fn reconcile_packages(
        &self,
        _kind: ExternalInvocationKind,
        _capability: &str,
        _action: &str,
    ) -> Result<
        Vec<agent_runtime_contracts::ReconciliationPackage>,
        agent_runtime_contracts::EffectLedgerError,
    > {
        Ok(Vec::new())
    }

    fn reconcile(
        &self,
        _transition: core_contracts::DurableTurnTransition<'_>,
        _promotion: Option<core_contracts::DurableTurnTransition<'_>>,
        _candidate: &agent_runtime_contracts::ReconciliationCandidate,
        _route: agent_runtime_contracts::ReconciliationRoute<'_>,
        _reference: &str,
    ) -> Result<(), agent_runtime_contracts::EffectLedgerError> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(agent_runtime_contracts::EffectLedgerError::Unavailable)
    }
}
