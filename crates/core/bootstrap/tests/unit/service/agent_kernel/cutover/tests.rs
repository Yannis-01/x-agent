//! cutover 单元测试：默认 OFF、武装门控（双读不一致/迁移冲突/会话不符拒绝）、
//! 状态机迁移守卫、证据幂等/冲突、回滚后再进入需新操作。使用最小 mock 端口，
//! 不驱动真实执行；真实排水/切流/回滚见集成测试 sdv_cutover.rs。

use super::*;
use crate::service::agent_kernel::migration::{ConflictCategory, MigrationConflict};
use agent_runtime_contracts::agent_kernel::{
    AdmitRun, AgentRuntime, CloseRunRequest, ControlAccepted, HistoryPage, LoadRun, LoopFactory,
    PublishBatch, PublishScan, RecoveryBatch, RecoveryScan, ResumeRun, ResumeRunRequest, RunHandle,
    RunLease, RunSnapshot, RunStore, RunSubscription, RuntimeSignal, StartRunRequest,
    SteerAccepted, SteerRunRequest,
};
use core_contracts::agent_kernel::{
    BarrierReceipt, BarrierRequest, CommitFacts, CommitReceipt, DigestAlgorithm, ExecutionPermit,
    OpenExecutionGate, RunLimits, SubjectRef,
};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use std::collections::BTreeSet;
use std::sync::Mutex;

// ---- 最小 mock 端口（武装/状态机测试不触达执行） ----

struct MockFactory;
impl LoopFactory for MockFactory {
    fn start<'a>(
        &'a self,
        _r: StartRunRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<RunHandle, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn resume<'a>(
        &'a self,
        _r: ResumeRunRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<RunHandle, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn recover<'a>(
        &'a self,
        _r: agent_runtime_contracts::agent_kernel::RecoveryScanRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
}

struct MockRuntime;
impl AgentRuntime for MockRuntime {
    fn snapshot<'a>(
        &'a self,
        _r: RunId,
    ) -> futures_util::future::BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn cancel<'a>(
        &'a self,
        _r: CancelRunRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<ControlAccepted, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn steer<'a>(
        &'a self,
        _r: SteerRunRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<SteerAccepted, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn subscribe<'a>(
        &'a self,
        _r: RunSubscription,
    ) -> BoxStream<'a, Result<RuntimeSignal, KernelError>> {
        futures_util::stream::empty().boxed()
    }
    fn close<'a>(
        &'a self,
        _r: CloseRunRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<ControlAccepted, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
}

struct MockStore;
impl RunStore for MockStore {
    fn admit<'a>(
        &'a self,
        _r: AdmitRun,
    ) -> futures_util::future::BoxFuture<'a, Result<RunLease, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn resume<'a>(
        &'a self,
        _r: ResumeRun,
    ) -> futures_util::future::BoxFuture<'a, Result<RunLease, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn load<'a>(
        &'a self,
        _r: LoadRun,
    ) -> futures_util::future::BoxFuture<'a, Result<RunSnapshot, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn history<'a>(
        &'a self,
        _q: HistoryQuery,
    ) -> futures_util::future::BoxFuture<'a, Result<HistoryPage, KernelError>> {
        Box::pin(async {
            Ok(HistoryPage {
                facts: Vec::new(),
                next: None,
            })
        })
    }
    fn commit<'a>(
        &'a self,
        _r: CommitFacts,
    ) -> futures_util::future::BoxFuture<'a, Result<CommitReceipt, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn open_execution_gate<'a>(
        &'a self,
        _r: OpenExecutionGate,
    ) -> futures_util::future::BoxFuture<'a, Result<ExecutionPermit, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn assert_pre_send_barrier<'a>(
        &'a self,
        _r: BarrierRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<BarrierReceipt, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn scan_recovery<'a>(
        &'a self,
        _r: RecoveryScan,
    ) -> futures_util::future::BoxFuture<'a, Result<RecoveryBatch, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
    fn scan_publishable<'a>(
        &'a self,
        _r: PublishScan,
    ) -> futures_util::future::BoxFuture<'a, Result<PublishBatch, KernelError>> {
        Box::pin(async { Err(KernelError::new(KernelErrorCode::NotReady, "mock")) })
    }
}

/// 可控边界夹具：真实门禁语义（关闭后拒绝），带负向旋钮。
pub struct MockBoundary {
    pub entry: Mutex<WriteEntryState>,
    pub owned: Mutex<BTreeSet<String>>,
    pub inflight: Mutex<LegacyInflight>,
    pub close_works: Mutex<bool>,
    pub probe_accepts_when_closed: Mutex<bool>,
}

impl MockBoundary {
    fn new() -> Self {
        Self {
            entry: Mutex::new(WriteEntryState::Open),
            owned: Mutex::new(BTreeSet::new()),
            inflight: Mutex::new(LegacyInflight::default()),
            close_works: Mutex::new(true),
            probe_accepts_when_closed: Mutex::new(false),
        }
    }
}

impl LegacyBoundary for MockBoundary {
    fn close_new_work<'a>(
        &'a self,
        _s: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<(), CutoverError>> {
        Box::pin(async move {
            let works = *self.close_works.lock().expect("lock");
            if works {
                *self.entry.lock().expect("lock") = WriteEntryState::Closed;
            }
            Ok(())
        })
    }
    fn retire_write_entry<'a>(
        &'a self,
        _s: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<(), CutoverError>> {
        Box::pin(async move {
            *self.entry.lock().expect("lock") = WriteEntryState::Retired;
            Ok(())
        })
    }
    fn reopen_new_work<'a>(
        &'a self,
        _s: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<(), CutoverError>> {
        Box::pin(async move {
            *self.entry.lock().expect("lock") = WriteEntryState::Open;
            Ok(())
        })
    }
    fn write_entry<'a>(
        &'a self,
        _s: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<WriteEntryState, CutoverError>> {
        Box::pin(async move { Ok(*self.entry.lock().expect("lock")) })
    }
    fn probe_write<'a>(
        &'a self,
        _s: &'a SessionId,
        turn: &'a TurnId,
    ) -> futures_util::future::BoxFuture<'a, Result<WriteProbe, CutoverError>> {
        Box::pin(async move {
            let entry = *self.entry.lock().expect("lock");
            let owned = self.owned.lock().expect("lock").contains(turn.as_str());
            let force = *self.probe_accepts_when_closed.lock().expect("lock");
            if entry == WriteEntryState::Open && !owned && !force {
                Ok(WriteProbe::Accepted)
            } else if force && !owned {
                Ok(WriteProbe::Accepted)
            } else {
                Ok(WriteProbe::Rejected)
            }
        })
    }
    fn mark_kernel_owned<'a>(
        &'a self,
        _s: &'a SessionId,
        turns: &'a [TurnId],
    ) -> futures_util::future::BoxFuture<'a, Result<(), CutoverError>> {
        Box::pin(async move {
            let mut owned = self.owned.lock().expect("lock");
            for turn in turns {
                owned.insert(turn.as_str().to_owned());
            }
            Ok(())
        })
    }
    fn inflight<'a>(
        &'a self,
        _s: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<LegacyInflight, CutoverError>> {
        Box::pin(async move { Ok(self.inflight.lock().expect("lock").clone()) })
    }
}

fn label_digest(label: &str) -> core_contracts::agent_kernel::Digest {
    core_contracts::agent_kernel::Digest::new(
        DigestAlgorithm::Sha256,
        digest::sha256_hex(label.as_bytes()),
    )
    .expect("fixture digest")
}

fn binding_facts() -> super::super::host_adapter::HostBindingFacts {
    super::super::host_adapter::HostBindingFacts {
        subject: SubjectRef {
            subject_kind: "user".to_owned(),
            subject_id: "subject-1".into(),
        },
        tool_catalog_digest: label_digest("catalog"),
        policy_generation: 1,
        policy_digest: label_digest("policy"),
        permission_boundary_digest: label_digest("boundary"),
        config_snapshot: serde_json::json!({"base": "unit"}),
        default_limits: RunLimits {
            max_turns: Some(8),
            max_total_tokens: Some(100_000),
            total_time_ms: Some(60_000),
        },
    }
}

fn coordinator(
    config: CutoverConfig,
) -> (
    CutoverCoordinator,
    Arc<MockBoundary>,
    Arc<KernelHostAdapter>,
) {
    let boundary = Arc::new(MockBoundary::new());
    let bindings = super::super::host_adapter::BindingBuilder::new(binding_facts()).expect("facts");
    let adapter = Arc::new(KernelHostAdapter::new(
        Arc::new(
            agent_runtime_contracts::agent_kernel::AgentKernelLoopFactoryService {
                api: Box::new(MockFactory),
            },
        ),
        Arc::new(
            agent_runtime_contracts::agent_kernel::AgentKernelRuntimeService {
                api: Box::new(MockRuntime),
            },
        ),
        Some(Arc::new(
            agent_runtime_contracts::agent_kernel::AgentKernelRunStoreService {
                api: Box::new(MockStore),
            },
        )),
        bindings,
    ));
    (
        CutoverCoordinator::new(config, boundary.clone(), adapter.clone()),
        boundary,
        adapter,
    )
}

fn enabled() -> CutoverConfig {
    CutoverConfig {
        enabled: true,
        ..Default::default()
    }
}

fn session() -> SessionId {
    SessionId::new("session-cutover-unit")
}

fn dual(consistent: bool) -> DualReadReport {
    DualReadReport {
        schema_version: 1,
        session_id: session().as_str().to_owned(),
        prompt_key: "p1".to_owned(),
        consistent,
        cutover_blocked: !consistent,
        checks: Vec::new(),
        mismatches: if consistent {
            Vec::new()
        } else {
            vec![super::super::dual_read::DualReadMismatch {
                category: "result.reply".to_owned(),
                legacy: "a".to_owned(),
                kernel: "b".to_owned(),
            }]
        },
    }
}

fn import(conflicts: bool) -> ImportReport {
    ImportReport {
        schema_version: 1,
        session_id: session().as_str().to_owned(),
        imported: Default::default(),
        skipped_idempotent: 0,
        links: Vec::new(),
        watermarks: Vec::new(),
        conflicts: if conflicts {
            vec![MigrationConflict {
                category: ConflictCategory::DuplicateSideEffect,
                legacy_kind: "v1_effect".to_owned(),
                legacy_id: "inv-1".to_owned(),
                target_turn_id: None,
                target_run_id: None,
                reason: "fixture conflict".to_owned(),
            }]
        } else {
            Vec::new()
        },
        pending_approvals: Vec::new(),
        unknown_effects: Vec::new(),
        confirmed_effects: 0,
        not_published_effects: 0,
        cutover_blocked: conflicts,
        read_only: true,
    }
}

#[test]
fn default_config_is_off_with_session_granularity() {
    let config = CutoverConfig::default();
    assert!(!config.enabled);
    assert_eq!(config.granularity, CutoverGranularity::Session);
    assert_eq!(CutoverPhase::default(), CutoverPhase::Idle);
}

#[test]
fn arm_rejected_when_disabled() {
    let (coordinator, boundary, _adapter) = coordinator(CutoverConfig::default());
    let result = coordinator.arm(&session(), "op-1", &dual(true), &import(false));
    assert!(matches!(result, Err(CutoverError::Disabled)));
    assert_eq!(
        coordinator.phase(&session()).expect("phase"),
        CutoverPhase::Idle
    );
    // 默认 OFF：v2 写入口保持开放，不切流。
    assert_eq!(*boundary.entry.lock().expect("lock"), WriteEntryState::Open);
}

#[test]
fn arm_rejects_inconsistent_dual_read() {
    let (coordinator, _, _) = coordinator(enabled());
    let result = coordinator.arm(&session(), "op-1", &dual(false), &import(false));
    assert!(matches!(result, Err(CutoverError::DualReadInconsistent)));
    assert_eq!(
        coordinator.phase(&session()).expect("phase"),
        CutoverPhase::Idle
    );
}

#[test]
fn arm_rejects_migration_conflicts() {
    let (coordinator, _, _) = coordinator(enabled());
    let result = coordinator.arm(&session(), "op-1", &dual(true), &import(true));
    assert!(matches!(result, Err(CutoverError::MigrationConflicts)));
    assert_eq!(
        coordinator.phase(&session()).expect("phase"),
        CutoverPhase::Idle
    );
}

#[test]
fn arm_rejects_session_mismatch() {
    let (coordinator, _, _) = coordinator(enabled());
    let other = SessionId::new("other-session");
    let result = coordinator.arm(&other, "op-1", &dual(true), &import(false));
    assert!(matches!(result, Err(CutoverError::EvidenceSessionMismatch)));
}

#[test]
fn arm_rejects_turn_granularity_pending_adjudication() {
    let config = CutoverConfig {
        enabled: true,
        granularity: CutoverGranularity::Turn,
        ..Default::default()
    };
    let (coordinator, _, _) = coordinator(config);
    let result = coordinator.arm(&session(), "op-1", &dual(true), &import(false));
    assert!(matches!(result, Err(CutoverError::PendingAdjudication(_))));
}

#[test]
fn arm_clean_evidence_then_disarm() {
    let (coordinator, _, _) = coordinator(enabled());
    let receipt = coordinator
        .arm(&session(), "op-1", &dual(true), &import(false))
        .expect("arm");
    assert_eq!(receipt.phase, CutoverPhase::Armed);
    assert!(receipt.dual_consistent);
    assert_eq!(receipt.migration_conflicts, 0);
    assert_eq!(
        coordinator.phase(&session()).expect("phase"),
        CutoverPhase::Armed
    );
    coordinator.disarm(&session()).expect("disarm");
    assert_eq!(
        coordinator.phase(&session()).expect("phase"),
        CutoverPhase::Idle
    );
    // 非 Armed 解除武装拒绝。
    assert!(matches!(
        coordinator.disarm(&session()),
        Err(CutoverError::InvalidTransition { .. })
    ));
}

#[test]
fn arm_idempotent_same_op_and_evidence_conflict() {
    let (coordinator, _, _) = coordinator(enabled());
    let first = coordinator
        .arm(&session(), "op-1", &dual(true), &import(false))
        .expect("arm");
    let again = coordinator
        .arm(&session(), "op-1", &dual(true), &import(false))
        .expect("idempotent");
    assert_eq!(first.evidence_digest, again.evidence_digest);
    // 同操作异证据（均一致但正文不同）：冲突，不静默合并。
    let dual2 = DualReadReport {
        prompt_key: "p2".to_owned(),
        ..dual(true)
    };
    let conflict = coordinator.arm(&session(), "op-1", &dual2, &import(false));
    assert!(matches!(conflict, Err(CutoverError::EvidenceConflict)));
}

#[tokio::test]
async fn transition_guards_reject_out_of_order_steps() {
    let (coordinator, _, _) = coordinator(enabled());
    let s = session();
    assert!(matches!(
        coordinator.begin_drain(&s).await,
        Err(CutoverError::InvalidTransition {
            from: CutoverPhase::Idle,
            ..
        })
    ));
    assert!(matches!(
        coordinator.converge(&s).await,
        Err(CutoverError::InvalidTransition { .. })
    ));
    assert!(matches!(
        coordinator.switch(&s).await,
        Err(CutoverError::InvalidTransition { .. })
    ));
    assert!(matches!(
        coordinator.rollback(&s).await,
        Err(CutoverError::InvalidTransition { .. })
    ));
    coordinator
        .arm(&s, "op-1", &dual(true), &import(false))
        .expect("arm");
    // Armed 不能直接切流/回滚。
    assert!(matches!(
        coordinator.switch(&s).await,
        Err(CutoverError::InvalidTransition {
            from: CutoverPhase::Armed,
            ..
        })
    ));
    assert!(matches!(
        coordinator.rollback(&s).await,
        Err(CutoverError::InvalidTransition {
            from: CutoverPhase::Armed,
            ..
        })
    ));
}

#[tokio::test]
async fn begin_drain_requires_real_gate_closure() {
    let (coordinator, boundary, adapter) = coordinator(enabled());
    let s = session();
    // 登记一个 Turn，使关闭后的写探测有真实目标。
    let turn = super::super::host_adapter::turn_id_for(&s, "p1").expect("turn");
    let run = RunId::new("run-mock");
    let op = super::super::host_adapter::operation_id_for(&s, "p1").expect("op");
    adapter
        .identity()
        .register_prompt(&s, "p1", "fp", &turn, &run, &op)
        .expect("register");
    coordinator
        .arm(&s, "op-1", &dual(true), &import(false))
        .expect("arm");
    // 关闭失效（仅配置改名）：拒绝进入排水。
    *boundary.close_works.lock().expect("lock") = false;
    assert!(matches!(
        coordinator.begin_drain(&s).await,
        Err(CutoverError::GateNotClosed)
    ));
    assert_eq!(coordinator.phase(&s).expect("phase"), CutoverPhase::Armed);
    // 关闭后写探测仍被接受：安全失败。
    *boundary.close_works.lock().expect("lock") = true;
    *boundary.probe_accepts_when_closed.lock().expect("lock") = true;
    assert!(matches!(
        coordinator.begin_drain(&s).await,
        Err(CutoverError::OldWriteStillAccepted)
    ));
    assert_eq!(coordinator.phase(&s).expect("phase"), CutoverPhase::Armed);
}

#[tokio::test]
async fn drain_incomplete_when_boundary_has_inflight() {
    let (coordinator, boundary, _adapter) = coordinator(enabled());
    let s = session();
    coordinator
        .arm(&s, "op-1", &dual(true), &import(false))
        .expect("arm");
    coordinator.begin_drain(&s).await.expect("drain");
    boundary
        .inflight
        .lock()
        .expect("lock")
        .active_runs
        .push("v2-run-live".to_owned());
    assert!(matches!(
        coordinator.converge(&s).await,
        Err(CutoverError::DrainIncomplete(_))
    ));
    assert!(matches!(
        coordinator.switch(&s).await,
        Err(CutoverError::DrainIncomplete(_))
    ));
    boundary.inflight.lock().expect("lock").active_runs.clear();
    let report = coordinator.converge(&s).await.expect("converge");
    assert!(report.complete);
    assert!(report.new_work_closed);
}

#[tokio::test]
async fn full_cycle_mock_and_reentry_requires_new_operation() {
    let (coordinator, boundary, _adapter) = coordinator(enabled());
    let s = session();
    coordinator
        .arm(&s, "op-1", &dual(true), &import(false))
        .expect("arm");
    coordinator.begin_drain(&s).await.expect("drain");
    let report = coordinator.converge(&s).await.expect("converge");
    assert!(report.complete);
    let receipt = coordinator.switch(&s).await.expect("switch");
    assert!(receipt.old_write_retired);
    assert!(receipt.protocol_unchanged);
    assert_eq!(
        coordinator.phase(&s).expect("phase"),
        CutoverPhase::Switched
    );
    assert_eq!(
        *boundary.entry.lock().expect("lock"),
        WriteEntryState::Retired
    );
    // 回滚：恢复新边界接纳，不删事实（mock 空事实），再进入需新操作。
    let rollback = coordinator.rollback(&s).await.expect("rollback");
    assert!(rollback.restored_for_new_boundaries);
    assert!(!rollback.unknown_rewritten);
    assert!(rollback.reentry_requires_fresh_evidence);
    assert_eq!(
        coordinator.phase(&s).expect("phase"),
        CutoverPhase::RolledBack
    );
    assert_eq!(*boundary.entry.lock().expect("lock"), WriteEntryState::Open);
    // 旧操作身份已消费：再进入拒绝。
    assert!(matches!(
        coordinator.arm(&s, "op-1", &dual(true), &import(false)),
        Err(CutoverError::StaleEvidence)
    ));
    // 新操作＋新双读证据：可再武装。
    coordinator
        .arm(&s, "op-2", &dual(true), &import(false))
        .expect("re-arm");
    assert_eq!(coordinator.phase(&s).expect("phase"), CutoverPhase::Armed);
}
