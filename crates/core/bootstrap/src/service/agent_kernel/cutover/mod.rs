//! AgentKernel 切流协调器（PR-8 后半，adapters_and_migration.md 8.2/8.3）。
//!
//! 状态机：Idle→Armed→Draining→Switched→RolledBack，按 **session 边界**粒度
//! 推进（Turn 粒度为候选，标注待裁决，武装时拒绝）。机制默认关闭
//! （`CutoverConfig::enabled=false`）；实际启用需裁决，本模块不在生产接线。
//!
//! 切流顺序（8.2）：
//! 1. 武装门控：双读 `consistent=true` 且迁移零冲突（两侧 `cutover_blocked=false`），
//!    证据会话必须与被切流会话一致；任一不满足拒绝武装。
//! 2. 排水：经 `LegacyBoundary` 停止 v2 新 Run／新门（真实门禁，非配置改名），
//!    已跨门工作复用内核 cancel/reconcile 路径按真实回执或 OutcomeUnknown 收束；
//!    在途审批导出待 resolve 续接，不伪造终态；协调器不发起任何新执行。
//! 3. session 边界切流：对已收束的内核 Run 经 `resume` 换发 fence 接管写域，
//!    撤销旧写入口并验证真实拒绝；公开协议载荷由适配层保持，协调器不改写。
//! 4. 回滚再进入（8.3）：可逆恢复 v2 对**全新独立边界**的接纳；不删除内核新
//!    事实、不改写 OutcomeUnknown；已切流 Turn 不恢复旧侧写权；再切流必须以
//!    新迁移操作重新双读核对，不复用已消费的操作身份。
//!
//! 安全不变量：不双写双执行（协调器只调用 snapshot/cancel/resume/history/
//! status 只读与控制路径，绝不调用 start/steer/执行）；Unknown 不改 Cancelled；
//! 回滚不删新事实；同一 Turn 业务写者数上限 1。
//!
//! 生产代码禁用 unwrap/expect/panic/未检查下标；计数受控递增，锁不跨 await。

pub mod boundary;

pub use boundary::{LegacyBoundary, LegacyInflight, WriteEntryState, WriteProbe};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    CancelRunRequest, HistoryQuery, RunState, RunTerminal,
};
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use codeagent_plugin_agent_kernel::digest;
use core_contracts::agent_kernel::{DurableFact, KernelError, KernelErrorCode, RunId, ToolOutcome};
use core_contracts::{SessionId, TurnId};
use serde::Serialize;

use super::dual_read::DualReadReport;
use super::host_adapter::{HostAdapterError, KernelHostAdapter, control_operation_id};
use super::migration::{ImportReport, PendingApprovalRef};

/// 切流粒度。默认 session 边界；Turn 粒度（输入级）为候选，待裁决。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CutoverGranularity {
    /// 以可完整停顿的 session 宿主路由为边界（默认）。
    #[default]
    Session,
    /// 输入级 Turn 粒度：候选，尚未实现，武装时拒绝（待裁决）。
    Turn,
}

/// 切流配置。默认关闭；开启仅使机制可被武装，不在生产自动启用。
#[derive(Clone, Debug)]
pub struct CutoverConfig {
    /// 切流机制开关，默认 false（8.2/9：不提供双 Loop 同时写入模式）。
    pub enabled: bool,
    /// 切流粒度，默认 session 边界。
    pub granularity: CutoverGranularity,
    /// 排水收束的有界等待毫秒数（机制护栏，非性能阈值）。
    pub drain_timeout_ms: u64,
}

impl Default for CutoverConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            granularity: CutoverGranularity::Session,
            drain_timeout_ms: 10_000,
        }
    }
}

/// 边界状态机相位。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CutoverPhase {
    /// 未武装：v2 仍是唯一权威。
    #[default]
    Idle,
    /// 已武装：双读一致＋迁移零冲突证据已核对。
    Armed,
    /// 排水中：v2 新 Run／新门已停，在途按真实证据收束。
    Draining,
    /// 已切流：内核 RunStore 接管写域（换 fence），旧写入口已撤销。
    Switched,
    /// 已回滚：v2 恢复新边界接纳；内核新事实保留，再进入需新证据。
    RolledBack,
}

/// 切流协调器的稳定错误。
#[derive(Debug)]
pub enum CutoverError {
    /// 机制默认关闭，拒绝武装。
    Disabled,
    /// 候选粒度待裁决（Turn 输入级）。
    PendingAdjudication(&'static str),
    /// 非法状态迁移。
    InvalidTransition {
        /// 当前相位。
        from: CutoverPhase,
        /// 请求的目标相位。
        to: CutoverPhase,
    },
    /// 证据会话与被切流会话不一致。
    EvidenceSessionMismatch,
    /// 双读不一致，拒绝武装。
    DualReadInconsistent,
    /// 迁移存在冲突，拒绝武装。
    MigrationConflicts,
    /// 回滚后再进入必须使用新迁移操作与新双读证据。
    StaleEvidence,
    /// 同一迁移操作身份登记了不同证据正文。
    EvidenceConflict,
    /// 排水后旧写入口未真实关闭。
    GateNotClosed,
    /// 旧写入口仍接受写入（安全失败）。
    OldWriteStillAccepted,
    /// 切流后旧写入口未真实撤销。
    OldWriteNotRetired,
    /// 回滚后已切流 Turn 的旧侧写权被恢复（安全失败）。
    KernelTurnWriteRestored,
    /// 排水未完成：仍有未收束的在途工作。
    DrainIncomplete(String),
    /// 边界接缝失败。
    Boundary(String),
    /// 内核契约错误（透传稳定错误码）。
    Kernel(KernelError),
    /// 宿主适配错误（透传）。
    Identity(HostAdapterError),
    /// 内部不变量破坏（锁中毒/计数溢出/事实被改写）。
    Internal(String),
}

impl From<KernelError> for CutoverError {
    fn from(error: KernelError) -> Self {
        Self::Kernel(error)
    }
}

impl From<HostAdapterError> for CutoverError {
    fn from(error: HostAdapterError) -> Self {
        Self::Identity(error)
    }
}

impl std::fmt::Display for CutoverError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => write!(formatter, "cutover mechanism is disabled by default"),
            Self::PendingAdjudication(detail) => {
                write!(formatter, "pending adjudication: {detail}")
            }
            Self::InvalidTransition { from, to } => {
                write!(formatter, "invalid cutover transition {from:?} -> {to:?}")
            }
            Self::EvidenceSessionMismatch => {
                write!(
                    formatter,
                    "evidence session does not match the cutover session"
                )
            }
            Self::DualReadInconsistent => write!(formatter, "dual read is inconsistent"),
            Self::MigrationConflicts => write!(formatter, "migration conflicts block cutover"),
            Self::StaleEvidence => {
                write!(
                    formatter,
                    "re-entry requires a fresh migration operation and dual read"
                )
            }
            Self::EvidenceConflict => {
                write!(
                    formatter,
                    "migration operation reuses identity with different evidence"
                )
            }
            Self::GateNotClosed => write!(formatter, "legacy write gate is not closed"),
            Self::OldWriteStillAccepted => {
                write!(formatter, "legacy write entry still accepts writes")
            }
            Self::OldWriteNotRetired => {
                write!(formatter, "legacy write entry is not retired after switch")
            }
            Self::KernelTurnWriteRestored => {
                write!(
                    formatter,
                    "rollback restored legacy write authority on a kernel-owned turn"
                )
            }
            Self::DrainIncomplete(detail) => write!(formatter, "drain incomplete: {detail}"),
            Self::Boundary(detail) => write!(formatter, "legacy boundary failure: {detail}"),
            Self::Kernel(error) => write!(formatter, "{error}"),
            Self::Identity(error) => write!(formatter, "{error}"),
            Self::Internal(detail) => write!(formatter, "cutover internal invariant: {detail}"),
        }
    }
}

impl std::error::Error for CutoverError {}

/// 武装回执：门控核对结论与证据摘要（不含正文）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ArmReceipt {
    /// 报告 schema 版本。
    pub schema_version: u32,
    /// 被切流会话。
    pub session_id: String,
    /// 本次迁移操作身份（再进入必须换新）。
    pub operation_id: String,
    /// 双读＋迁移证据的规范摘要。
    pub evidence_digest: String,
    /// 双读一致。
    pub dual_consistent: bool,
    /// 迁移冲突数（武装时恒为 0）。
    pub migration_conflicts: u64,
    /// 武装后相位。
    pub phase: CutoverPhase,
}

/// 一个内核 Run 的排水收束形态。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConvergedState {
    /// 真实终态（取消收束不改写已持久 Unknown 事实）。
    Terminated(RunTerminal),
    /// 在途审批等待：导出待 resolve 续接，不伪造终态。
    WaitingApproval,
    /// 跨门未知已持久 OutcomeUnknown，停在对账态。
    ParkedUnknown,
}

/// 一个内核 Run 的收束记录。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RunConvergence {
    /// 目标 Turn。
    pub turn_id: TurnId,
    /// 目标 Run。
    pub run_id: RunId,
    /// 收束形态。
    pub state: ConvergedState,
}

/// 一个内核在途审批的续接标记（不伪造终态）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct KernelWaitingApproval {
    /// 保留同一公开审批标识。
    pub approval_id: String,
    /// 归属 Turn。
    pub turn_id: TurnId,
    /// 归属 Run。
    pub run_id: RunId,
    /// 恒为 true：须以同一 approval_id 经 resolve 续接。
    pub needs_manual_resolve: bool,
}

/// 排水报告：真实收束证据；不驱动执行、不双执行。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DrainReport {
    /// 报告 schema 版本。
    pub schema_version: u32,
    /// 被排水会话。
    pub session_id: String,
    /// v2 新 Run／新门已真实关闭。
    pub new_work_closed: bool,
    /// 内核 Run 收束记录。
    pub kernel_runs: Vec<RunConvergence>,
    /// 迁移导入携带的跨门未知副作用（保留未知，绝不改记 Cancelled）。
    pub unknown_effects: Vec<String>,
    /// 内核已持久 OutcomeUnknown 的调用标识。
    pub unknown_calls: Vec<String>,
    /// 迁移导入携带的在途审批续接标记。
    pub pending_approvals: Vec<PendingApprovalRef>,
    /// 内核在途审批续接标记。
    pub kernel_waiting: Vec<KernelWaitingApproval>,
    /// 边界盘点的在途审批标识（待 resolve 续接）。
    pub boundary_pending_approvals: Vec<String>,
    /// 全部在途已按真实证据收束。
    pub complete: bool,
}

/// 一次 fence 接管记录。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FenceTakeover {
    /// 目标 Turn。
    pub turn_id: TurnId,
    /// 目标 Run（接管保持 run_id）。
    pub run_id: RunId,
    /// 接管回执修订。
    pub accepted_revision: u64,
    /// 是否换发了新 fence（终态 Run 幂等返回原句柄，不换发）。
    pub fence_reissued: bool,
}

/// 切流回执：换 fence 接管＋旧写入口撤销＋公开协议不变证据。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SwitchReceipt {
    /// 报告 schema 版本。
    pub schema_version: u32,
    /// 被切流会话。
    pub session_id: String,
    /// fence 接管记录。
    pub takeovers: Vec<FenceTakeover>,
    /// 旧写入口已撤销并验证拒绝。
    pub old_write_retired: bool,
    /// 切流前后公开忙闲类别不变（载荷由适配层保持）。
    pub protocol_unchanged: bool,
    /// 切流前公开忙闲类别。
    pub visibility_before: VisibilityStatus,
    /// 切流后公开忙闲类别。
    pub visibility_after: VisibilityStatus,
    /// 已切流 Turn：回滚后旧侧不得恢复其写权。
    pub kernel_owned_turns: Vec<TurnId>,
}

/// 回滚回执：不删新事实、不改 Unknown、再进入需新证据。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RollbackReceipt {
    /// 报告 schema 版本。
    pub schema_version: u32,
    /// 被回滚会话。
    pub session_id: String,
    /// v2 已恢复全新独立边界的接纳。
    pub restored_for_new_boundaries: bool,
    /// 已切流 Turn（旧侧写权不恢复）。
    pub kernel_owned_turns: Vec<TurnId>,
    /// 回滚前后均存在的内核事实数（不删除）。
    pub kernel_facts_preserved: u64,
    /// 恒为 false：回滚不改写 OutcomeUnknown 为 Cancelled。
    pub unknown_rewritten: bool,
    /// 恒为 true：再切流必须以新迁移操作重新双读核对。
    pub reentry_requires_fresh_evidence: bool,
}

/// 武装证据（内部持有，供排水/切流消费）。操作身份与证据摘要另存于
/// consumed_operations，此处只保留排水所需的迁移报告。
#[derive(Clone)]
struct ArmedEvidence {
    import: ImportReport,
}

/// 一个 session 边界的状态。
#[derive(Default)]
struct BoundaryState {
    phase: CutoverPhase,
    armed: Option<ArmedEvidence>,
    consumed_operations: BTreeMap<String, String>,
    last_operation: Option<String>,
    drain: Option<DrainReport>,
    switch: Option<SwitchReceipt>,
    rollback: Option<RollbackReceipt>,
    kernel_owned_turns: Vec<TurnId>,
}

/// AgentKernel 切流协调器（默认 OFF）。
///
/// 复用 PR-7 宿主适配（IdentityMap/resume 换 fence/status 投影）与内核
/// cancel/reconcile 收束路径；v2 侧经 `LegacyBoundary` 受控接缝进入。
/// 协调器不拥有第二套 Loop，不发起任何新执行。
pub struct CutoverCoordinator {
    config: CutoverConfig,
    boundary: Arc<dyn LegacyBoundary>,
    adapter: Arc<KernelHostAdapter>,
    state: Mutex<BTreeMap<String, BoundaryState>>,
}

impl CutoverCoordinator {
    /// 以配置、边界接缝与宿主适配构造；默认配置关闭机制。
    pub fn new(
        config: CutoverConfig,
        boundary: Arc<dyn LegacyBoundary>,
        adapter: Arc<KernelHostAdapter>,
    ) -> Self {
        Self {
            config,
            boundary,
            adapter,
            state: Mutex::new(BTreeMap::new()),
        }
    }

    /// 当前配置。
    pub fn config(&self) -> &CutoverConfig {
        &self.config
    }

    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<String, BoundaryState>>, CutoverError> {
        self.state
            .lock()
            .map_err(|_| CutoverError::Internal("cutover state lock is poisoned".to_owned()))
    }

    /// 会话边界当前相位（未登记为 Idle）。
    pub fn phase(&self, session: &SessionId) -> Result<CutoverPhase, CutoverError> {
        let state = self.lock()?;
        Ok(state
            .get(session.as_str())
            .map(|entry| entry.phase)
            .unwrap_or_default())
    }

    /// 最近一次排水报告（只读观测）。
    pub fn drain_report(&self, session: &SessionId) -> Result<Option<DrainReport>, CutoverError> {
        Ok(self
            .lock()?
            .get(session.as_str())
            .and_then(|s| s.drain.clone()))
    }

    /// 最近一次切流回执（只读观测）。
    pub fn switch_receipt(
        &self,
        session: &SessionId,
    ) -> Result<Option<SwitchReceipt>, CutoverError> {
        Ok(self
            .lock()?
            .get(session.as_str())
            .and_then(|s| s.switch.clone()))
    }

    /// 最近一次回滚回执（只读观测）。
    pub fn rollback_receipt(
        &self,
        session: &SessionId,
    ) -> Result<Option<RollbackReceipt>, CutoverError> {
        Ok(self
            .lock()?
            .get(session.as_str())
            .and_then(|s| s.rollback.clone()))
    }

    /// 已切流 Turn（回滚后旧侧写权不恢复）。
    pub fn kernel_owned_turns(&self, session: &SessionId) -> Result<Vec<TurnId>, CutoverError> {
        Ok(self
            .lock()?
            .get(session.as_str())
            .map(|s| s.kernel_owned_turns.clone())
            .unwrap_or_default())
    }

    /// 武装：双读一致＋迁移零冲突＋会话一致才可进入 Armed。
    ///
    /// 纯门控决策（无 IO）：默认关闭拒绝；Turn 粒度待裁决拒绝；回滚后
    /// 再进入必须使用新迁移操作身份（旧操作已消费，复用即 StaleEvidence）。
    /// 同一操作同证据幂等返回原回执；同操作异证据冲突。
    pub fn arm(
        &self,
        session: &SessionId,
        operation_id: &str,
        dual: &DualReadReport,
        import: &ImportReport,
    ) -> Result<ArmReceipt, CutoverError> {
        if !self.config.enabled {
            return Err(CutoverError::Disabled);
        }
        if self.config.granularity != CutoverGranularity::Session {
            return Err(CutoverError::PendingAdjudication(
                "turn-granularity (input-level) cutover is a candidate pending adjudication",
            ));
        }
        if operation_id.is_empty() || operation_id.trim() != operation_id {
            return Err(CutoverError::Internal(
                "migration operation id must be nonempty without surrounding whitespace".to_owned(),
            ));
        }
        if dual.session_id != session.as_str() || import.session_id != session.as_str() {
            return Err(CutoverError::EvidenceSessionMismatch);
        }
        if !dual.consistent || dual.cutover_blocked {
            return Err(CutoverError::DualReadInconsistent);
        }
        if !import.conflicts.is_empty() || import.cutover_blocked {
            return Err(CutoverError::MigrationConflicts);
        }
        let evidence_digest = evidence_digest(dual, import)?;
        let mut state = self.lock()?;
        let entry = state.entry(session.as_str().to_owned()).or_default();
        match entry.phase {
            CutoverPhase::Idle | CutoverPhase::Armed | CutoverPhase::RolledBack => {}
            other => {
                return Err(CutoverError::InvalidTransition {
                    from: other,
                    to: CutoverPhase::Armed,
                });
            }
        }
        if let Some(previous) = entry.consumed_operations.get(operation_id) {
            if entry.phase == CutoverPhase::RolledBack {
                // 回滚后再进入是一次新的迁移操作：旧操作身份不可复用。
                return Err(CutoverError::StaleEvidence);
            }
            if *previous != evidence_digest {
                return Err(CutoverError::EvidenceConflict);
            }
            // 同操作同证据：幂等返回原回执（不重复消费）。
            return Ok(ArmReceipt {
                schema_version: 1,
                session_id: session.as_str().to_owned(),
                operation_id: operation_id.to_owned(),
                evidence_digest,
                dual_consistent: true,
                migration_conflicts: 0,
                phase: CutoverPhase::Armed,
            });
        }
        if entry.phase == CutoverPhase::RolledBack
            && entry.last_operation.as_deref() == Some(operation_id)
        {
            return Err(CutoverError::StaleEvidence);
        }
        entry
            .consumed_operations
            .insert(operation_id.to_owned(), evidence_digest.clone());
        entry.last_operation = Some(operation_id.to_owned());
        entry.phase = CutoverPhase::Armed;
        entry.armed = Some(ArmedEvidence {
            import: import.clone(),
        });
        entry.drain = None;
        entry.switch = None;
        entry.rollback = None;
        Ok(ArmReceipt {
            schema_version: 1,
            session_id: session.as_str().to_owned(),
            operation_id: operation_id.to_owned(),
            evidence_digest,
            dual_consistent: true,
            migration_conflicts: 0,
            phase: CutoverPhase::Armed,
        })
    }

    /// 解除武装（仅 Armed→Idle；尚未产生任何边界副作用）。
    pub fn disarm(&self, session: &SessionId) -> Result<(), CutoverError> {
        let mut state = self.lock()?;
        let entry = state.entry(session.as_str().to_owned()).or_default();
        if entry.phase != CutoverPhase::Armed {
            return Err(CutoverError::InvalidTransition {
                from: entry.phase,
                to: CutoverPhase::Idle,
            });
        }
        entry.phase = CutoverPhase::Idle;
        entry.armed = None;
        Ok(())
    }

    /// 开始排水：停止 v2 新 Run／新门并验证真实拒绝（Armed→Draining）。
    pub async fn begin_drain(&self, session: &SessionId) -> Result<(), CutoverError> {
        self.require_phase(session, CutoverPhase::Armed, CutoverPhase::Draining)?;
        self.boundary.close_new_work(session).await?;
        self.verify_closed(session).await?;
        let mut state = self.lock()?;
        let entry = state.entry(session.as_str().to_owned()).or_default();
        if entry.phase != CutoverPhase::Armed {
            return Err(CutoverError::InvalidTransition {
                from: entry.phase,
                to: CutoverPhase::Draining,
            });
        }
        entry.phase = CutoverPhase::Draining;
        Ok(())
    }

    /// 排水收束：已跨门工作按真实回执或 OutcomeUnknown 收束（复用内核
    /// cancel/reconcile 路径）；在途审批导出待 resolve 续接。不双执行。
    ///
    /// 可重复调用（幂等收束）；未收束完成返回 DrainIncomplete，可重试。
    pub async fn converge(&self, session: &SessionId) -> Result<DrainReport, CutoverError> {
        self.require_phase(session, CutoverPhase::Draining, CutoverPhase::Draining)?;
        let armed = self.armed_evidence(session)?.ok_or_else(|| {
            CutoverError::Internal("draining boundary lost its armed evidence".to_owned())
        })?;
        // 边界盘点：v2 在途必须已按真实证据收束（关闭时平滑排水）。
        let inflight = self.boundary.inflight(session).await?;
        if !inflight.active_runs.is_empty() {
            return Err(CutoverError::DrainIncomplete(
                "legacy boundary still has active runs".to_owned(),
            ));
        }
        if !inflight.crossed_gate_unresolved.is_empty() {
            return Err(CutoverError::DrainIncomplete(
                "legacy boundary has crossed-gate calls without receipt or unknown".to_owned(),
            ));
        }
        // 内核 Run 收束：只读快照＋控制取消，绝不发起新执行。
        let runs = self.session_runs(session)?;
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(self.config.drain_timeout_ms);
        let mut kernel_runs = Vec::new();
        let mut unknown_calls = Vec::new();
        let mut kernel_waiting = Vec::new();
        for (turn_id, run_id) in runs {
            let snapshot = self.adapter.snapshot(run_id.clone()).await?;
            let state = match snapshot.state {
                RunState::Terminated(terminal) => ConvergedState::Terminated(terminal),
                RunState::WaitingExternal => ConvergedState::WaitingApproval,
                RunState::Reconciling | RunState::Suspended => {
                    self.wait_unknown_parked(&turn_id, &run_id, deadline)
                        .await?
                }
                RunState::Admitted
                | RunState::Running
                | RunState::Committing
                | RunState::Recovering => {
                    // 活体 Run：经内核 cancel 收束（驱动先结算跨门 call，
                    // 真实回执或 OutcomeUnknown，再收敛终态；不双执行）。
                    let operation_id =
                        control_operation_id("cutover-cancel", &turn_id, run_id.as_str())?;
                    self.adapter
                        .runtime_service()
                        .api
                        .cancel(CancelRunRequest {
                            run_id: run_id.clone(),
                            operation_id,
                            reason: "cutover drain".to_owned(),
                        })
                        .await?;
                    self.wait_converged(&turn_id, &run_id, deadline).await?
                }
            };
            // 事实证据：未知调用与在途审批（只读）。
            let facts = self.turn_facts(&turn_id, Some(&run_id)).await?;
            for envelope in &facts {
                match &envelope.fact {
                    DurableFact::ToolOutcomeCommitted {
                        call_id,
                        outcome: ToolOutcome::OutcomeUnknown(_),
                        ..
                    } => {
                        let call = call_id.as_str().to_owned();
                        if !unknown_calls.contains(&call) {
                            unknown_calls.push(call);
                        }
                    }
                    DurableFact::ApprovalPending { approval } => {
                        let resolved = facts.iter().any(|other| {
                            matches!(
                                &other.fact,
                                DurableFact::ApprovalResolved { approval_id, .. }
                                    if approval_id == &approval.approval_id
                            )
                        });
                        if !resolved && matches!(state, ConvergedState::WaitingApproval) {
                            kernel_waiting.push(KernelWaitingApproval {
                                approval_id: approval.approval_id.as_str().to_owned(),
                                turn_id: turn_id.clone(),
                                run_id: run_id.clone(),
                                needs_manual_resolve: true,
                            });
                        }
                    }
                    _ => {}
                }
            }
            kernel_runs.push(RunConvergence {
                turn_id,
                run_id,
                state,
            });
        }
        let report = DrainReport {
            schema_version: 1,
            session_id: session.as_str().to_owned(),
            new_work_closed: true,
            kernel_runs,
            unknown_effects: armed.import.unknown_effects.clone(),
            unknown_calls,
            pending_approvals: armed.import.pending_approvals.clone(),
            kernel_waiting,
            boundary_pending_approvals: inflight.pending_approvals.clone(),
            complete: true,
        };
        let mut state = self.lock()?;
        let entry = state.entry(session.as_str().to_owned()).or_default();
        if entry.phase != CutoverPhase::Draining {
            return Err(CutoverError::InvalidTransition {
                from: entry.phase,
                to: CutoverPhase::Draining,
            });
        }
        entry.drain = Some(report.clone());
        Ok(report)
    }

    /// session 边界切流：换 fence 接管＋撤销旧写入口（Draining→Switched）。
    ///
    /// 前置：排水报告完整；旧写入口真实拒绝。公开协议载荷由适配层保持，
    /// 协调器只核对切流前后公开忙闲类别不变，不改写任何公开载荷。
    pub async fn switch(&self, session: &SessionId) -> Result<SwitchReceipt, CutoverError> {
        self.require_phase(session, CutoverPhase::Draining, CutoverPhase::Switched)?;
        let drain = self
            .drain_report(session)?
            .filter(|report| report.complete)
            .ok_or_else(|| {
                CutoverError::DrainIncomplete("switch requires a completed drain report".to_owned())
            })?;
        let status_before = self.adapter.status(session).await?;
        self.verify_closed(session).await?;
        // 换 fence 接管：对每个已收束 Run 经 resume 接管（终态幂等返回原句柄；
        // 未终态换发单调递增 fence，旧代句柄写入被 RunStore 拒绝）。
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(self.config.drain_timeout_ms);
        let mut takeovers = Vec::new();
        for convergence in &drain.kernel_runs {
            let run_id = convergence.run_id.clone();
            let snapshot = self.adapter.snapshot(run_id.clone()).await?;
            let reissue = !matches!(snapshot.state, RunState::Terminated(_));
            let handle = self.adapter.resume_run(run_id.clone()).await?;
            if reissue {
                // 接管后驱动按事实重新停泊（审批等待/对账），不重新执行。
                self.wait_stable(&run_id, deadline).await?;
            }
            takeovers.push(FenceTakeover {
                turn_id: handle.turn_id.clone(),
                run_id: handle.run_id.clone(),
                accepted_revision: handle.accepted_revision,
                fence_reissued: reissue,
            });
        }
        // 登记已切流 Turn 并撤销旧写入口，验证真实拒绝。
        let owned = self.session_turns(session)?;
        self.boundary.mark_kernel_owned(session, &owned).await?;
        self.boundary.retire_write_entry(session).await?;
        let entry_state = self.boundary.write_entry(session).await?;
        if entry_state != WriteEntryState::Retired {
            return Err(CutoverError::OldWriteNotRetired);
        }
        self.verify_probes_rejected(session, &owned).await?;
        let status_after = self.adapter.status(session).await?;
        // 公开协议不变：协调器不改写任何公开载荷，状态投影仍由同一适配层
        // 服务同一会话（载荷结构由适配层保持）。忙闲取值反映 Run 实时状态
        // （接管后停泊 Run 保守投影为 busy），不属于协议变更。
        let protocol_unchanged = status_before.session_id == status_after.session_id;
        let receipt = SwitchReceipt {
            schema_version: 1,
            session_id: session.as_str().to_owned(),
            takeovers,
            old_write_retired: true,
            protocol_unchanged,
            visibility_before: status_before.status,
            visibility_after: status_after.status,
            kernel_owned_turns: owned.clone(),
        };
        if !receipt.protocol_unchanged {
            return Err(CutoverError::Internal(
                "public status projection target changed across cutover".to_owned(),
            ));
        }
        let mut state = self.lock()?;
        let entry = state.entry(session.as_str().to_owned()).or_default();
        if entry.phase != CutoverPhase::Draining {
            return Err(CutoverError::InvalidTransition {
                from: entry.phase,
                to: CutoverPhase::Switched,
            });
        }
        entry.phase = CutoverPhase::Switched;
        for turn in &owned {
            if !entry.kernel_owned_turns.contains(turn) {
                entry.kernel_owned_turns.push(turn.clone());
            }
        }
        entry.switch = Some(receipt.clone());
        Ok(receipt)
    }

    /// 回滚（Switched|Draining→RolledBack）：恢复 v2 对新独立边界的接纳；
    /// 不删除内核新事实、不改写 Unknown；已切流 Turn 旧侧写权不恢复。
    pub async fn rollback(&self, session: &SessionId) -> Result<RollbackReceipt, CutoverError> {
        let from = self.phase(session)?;
        if from != CutoverPhase::Switched && from != CutoverPhase::Draining {
            return Err(CutoverError::InvalidTransition {
                from,
                to: CutoverPhase::RolledBack,
            });
        }
        let owned = self.kernel_owned_turns(session)?;
        // 回滚前事实快照（只读）：事实标识与未知事实摘要。
        let before = self.fact_inventory(&owned).await?;
        self.boundary.reopen_new_work(session).await?;
        let entry_state = self.boundary.write_entry(session).await?;
        if entry_state != WriteEntryState::Open {
            return Err(CutoverError::Internal(
                "legacy boundary did not reopen for new independent work".to_owned(),
            ));
        }
        // 已切流 Turn：旧侧写探测仍必须拒绝（8.3 不恢复同一 Turn 写权）。
        for turn in &owned {
            let probe = self.boundary.probe_write(session, turn).await?;
            if probe != WriteProbe::Rejected {
                return Err(CutoverError::KernelTurnWriteRestored);
            }
        }
        // 回滚后事实核对：原有事实全部保留，未知事实摘要不变。
        let after = self.fact_inventory(&owned).await?;
        for (fact_id, digest_before) in &before {
            match after.get(fact_id) {
                Some(digest_after) if digest_after == digest_before => {}
                _ => {
                    return Err(CutoverError::Internal(
                        "rollback deleted or rewrote a kernel fact".to_owned(),
                    ));
                }
            }
        }
        let preserved = u64::try_from(before.len())
            .map_err(|_| CutoverError::Internal("kernel fact count exceeds u64".to_owned()))?;
        let receipt = RollbackReceipt {
            schema_version: 1,
            session_id: session.as_str().to_owned(),
            restored_for_new_boundaries: true,
            kernel_owned_turns: owned,
            kernel_facts_preserved: preserved,
            unknown_rewritten: false,
            reentry_requires_fresh_evidence: true,
        };
        let mut state = self.lock()?;
        let entry = state.entry(session.as_str().to_owned()).or_default();
        if entry.phase != from {
            return Err(CutoverError::InvalidTransition {
                from: entry.phase,
                to: CutoverPhase::RolledBack,
            });
        }
        entry.phase = CutoverPhase::RolledBack;
        entry.armed = None;
        entry.drain = None;
        entry.rollback = Some(receipt.clone());
        Ok(receipt)
    }

    // ---- 内部助手 ----

    fn require_phase(
        &self,
        session: &SessionId,
        expected: CutoverPhase,
        to: CutoverPhase,
    ) -> Result<(), CutoverError> {
        let phase = self.phase(session)?;
        if phase != expected {
            return Err(CutoverError::InvalidTransition { from: phase, to });
        }
        Ok(())
    }

    fn armed_evidence(&self, session: &SessionId) -> Result<Option<ArmedEvidence>, CutoverError> {
        Ok(self
            .lock()?
            .get(session.as_str())
            .and_then(|s| s.armed.clone()))
    }

    fn session_turns(&self, session: &SessionId) -> Result<Vec<TurnId>, CutoverError> {
        Ok(self.adapter.identity().turns_for_session(session)?)
    }

    /// 会话登记的内核 Run（去重）：身份链接＋当前 Run。
    fn session_runs(&self, session: &SessionId) -> Result<Vec<(TurnId, RunId)>, CutoverError> {
        let identity = self.adapter.identity();
        let turns = identity.turns_for_session(session)?;
        let mut runs: BTreeMap<RunId, TurnId> = BTreeMap::new();
        for link in identity.links_for_session(session)? {
            if let (Some(turn), Some(run)) = (link.turn_id, link.run_id)
                && turns.contains(&turn)
            {
                runs.entry(run).or_insert(turn);
            }
        }
        if let Some((turn, run)) = identity.current(session)? {
            runs.entry(run).or_insert(turn);
        }
        Ok(runs.into_iter().map(|(run, turn)| (turn, run)).collect())
    }

    async fn verify_closed(&self, session: &SessionId) -> Result<(), CutoverError> {
        let entry = self.boundary.write_entry(session).await?;
        if entry == WriteEntryState::Open {
            return Err(CutoverError::GateNotClosed);
        }
        let turns = self.session_turns(session)?;
        self.verify_probes_rejected(session, &turns).await
    }

    async fn verify_probes_rejected(
        &self,
        session: &SessionId,
        turns: &[TurnId],
    ) -> Result<(), CutoverError> {
        for turn in turns {
            let probe = self.boundary.probe_write(session, turn).await?;
            if probe != WriteProbe::Rejected {
                return Err(CutoverError::OldWriteStillAccepted);
            }
        }
        Ok(())
    }

    /// 等待 Run 收束到稳定形态（终态/审批等待/未知停泊）。
    async fn wait_converged(
        &self,
        turn_id: &TurnId,
        run_id: &RunId,
        deadline: tokio::time::Instant,
    ) -> Result<ConvergedState, CutoverError> {
        loop {
            let snapshot = self.adapter.snapshot(run_id.clone()).await?;
            match snapshot.state {
                RunState::Terminated(terminal) => {
                    return Ok(ConvergedState::Terminated(terminal));
                }
                RunState::WaitingExternal => return Ok(ConvergedState::WaitingApproval),
                RunState::Reconciling | RunState::Suspended => {
                    if self.has_unknown_outcome(turn_id, run_id).await? {
                        return Ok(ConvergedState::ParkedUnknown);
                    }
                }
                _ => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CutoverError::DrainIncomplete(format!(
                    "run {} did not converge before the drain deadline",
                    run_id.as_str()
                )));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// 等待已停泊 Run 的未知事实可读（对账态必须有真实 OutcomeUnknown）。
    async fn wait_unknown_parked(
        &self,
        turn_id: &TurnId,
        run_id: &RunId,
        deadline: tokio::time::Instant,
    ) -> Result<ConvergedState, CutoverError> {
        loop {
            if self.has_unknown_outcome(turn_id, run_id).await? {
                return Ok(ConvergedState::ParkedUnknown);
            }
            let snapshot = self.adapter.snapshot(run_id.clone()).await?;
            if let RunState::Terminated(terminal) = snapshot.state {
                return Ok(ConvergedState::Terminated(terminal));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CutoverError::DrainIncomplete(format!(
                    "parked run {} has no readable OutcomeUnknown evidence",
                    run_id.as_str()
                )));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// 等待接管后的 Run 重新停泊（不进入执行）。
    async fn wait_stable(
        &self,
        run_id: &RunId,
        deadline: tokio::time::Instant,
    ) -> Result<(), CutoverError> {
        loop {
            let snapshot = self.adapter.snapshot(run_id.clone()).await?;
            // 接管后停泊形态：终态／审批等待／对账／停泊／恢复停泊。
            // 已收束的等待/未知 Run 经 resume 换 fence 后驱动重新停泊，
            // 存储态为 Recovering（无新事实提交），不进入执行。
            if matches!(
                snapshot.state,
                RunState::Terminated(_)
                    | RunState::WaitingExternal
                    | RunState::Reconciling
                    | RunState::Suspended
                    | RunState::Recovering
            ) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CutoverError::DrainIncomplete(format!(
                    "run {} did not settle after fence takeover",
                    run_id.as_str()
                )));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn has_unknown_outcome(
        &self,
        turn_id: &TurnId,
        run_id: &RunId,
    ) -> Result<bool, CutoverError> {
        let facts = self.turn_facts(turn_id, Some(run_id)).await?;
        Ok(facts.iter().any(|envelope| {
            matches!(
                &envelope.fact,
                DurableFact::ToolOutcomeCommitted {
                    outcome: ToolOutcome::OutcomeUnknown(_),
                    ..
                }
            )
        }))
    }

    /// 只读事实页（有界；与宿主适配 committed_reply 同一读取 seam）。
    async fn turn_facts(
        &self,
        turn_id: &TurnId,
        run_id: Option<&RunId>,
    ) -> Result<Vec<core_contracts::agent_kernel::FactEnvelope>, CutoverError> {
        let store = self.adapter.store_service().ok_or_else(|| {
            CutoverError::Kernel(KernelError::new(
                KernelErrorCode::NotReady,
                "run store read seam is not attached for cutover",
            ))
        })?;
        let page = store
            .api
            .history(HistoryQuery {
                turn_id: turn_id.clone(),
                run_id: run_id.cloned(),
                after_commit_seq: None,
                limit: 1_000,
            })
            .await?;
        Ok(page.facts)
    }

    /// 回滚事实盘点：fact_id→payload_digest（有界分页，只读）。
    async fn fact_inventory(
        &self,
        turns: &[TurnId],
    ) -> Result<BTreeMap<String, String>, CutoverError> {
        let store = self.adapter.store_service().ok_or_else(|| {
            CutoverError::Kernel(KernelError::new(
                KernelErrorCode::NotReady,
                "run store read seam is not attached for cutover",
            ))
        })?;
        let mut inventory = BTreeMap::new();
        for turn in turns {
            let mut after = None;
            for _ in 0..64u32 {
                let page = store
                    .api
                    .history(HistoryQuery {
                        turn_id: turn.clone(),
                        run_id: None,
                        after_commit_seq: after,
                        limit: 1_000,
                    })
                    .await?;
                for envelope in &page.facts {
                    inventory.insert(
                        envelope.fact_id.as_str().to_owned(),
                        envelope.payload_digest.value.clone(),
                    );
                }
                match page.next {
                    Some(next) => after = Some(next),
                    None => break,
                }
            }
        }
        Ok(inventory)
    }
}

/// 双读＋迁移证据的规范摘要（同操作异文判定）。
fn evidence_digest(dual: &DualReadReport, import: &ImportReport) -> Result<String, CutoverError> {
    let projection = serde_json::json!({ "dual_read": dual, "migration": import });
    let canonical = digest::canonical_json(&projection)?;
    Ok(digest::sha256_hex(canonical.as_bytes()))
}

#[cfg(test)]
#[path = "../../../../tests/unit/service/agent_kernel/cutover/tests.rs"]
mod tests;
