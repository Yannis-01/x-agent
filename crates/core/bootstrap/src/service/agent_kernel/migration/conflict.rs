//! 迁移冲突检测（PR-8，adapters_and_migration.md 5.1 MigrationConflict/5.2/5.3/5.4）。
//!
//! 遗留状态与内核已提交事实不一致时登记冲突，不静默覆盖、不自动合并、
//! 不驱动执行：重复副作用、审批状态矛盾、终态冲突、同键异文、证据不可读、
//! 检查点绑定不一致。在途审批（Pending）不伪造终态，由协调器标记人工/resolve
//! 续接；跨门未知（Unconfirmed）不改记 Cancelled。

use std::collections::{BTreeMap, BTreeSet};

use core_contracts::agent_kernel::{ApprovalResolution, DurableFact, RunId};
use core_contracts::{TurnId, TurnState};
use serde::Serialize;

use super::reader::{KernelFactSnapshot, LegacyApprovalState, LegacyEffectState, LegacyFactBundle};
use crate::service::agent_kernel::dual_read::{TerminalCategory, terminal_from_kernel};

/// 冲突类别（受控枚举，报告只携带类别与标识，不携带正文）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictCategory {
    /// 重复副作用：同一幂等键多次调用，或遗留确认结果与内核已提交结果不一致。
    DuplicateSideEffect,
    /// 审批状态矛盾：遗留审批状态与内核 ApprovalResolved 事实不一致。
    ApprovalStateConflict,
    /// 终态冲突：遗留 Turn 终态与内核 RunTerminal 事实不一致。
    TerminalConflict,
    /// 同键异文：同一来源对象身份登记了不同内容摘要。
    SameKeyDifferentContent,
    /// 证据不可读：封存内容损坏，无法核对，禁止自动续跑。
    EvidenceUnreadable,
    /// 检查点绑定不一致：封存等待版本与外层持久记录不一致。
    CheckpointBindingConflict,
}

/// 一条迁移冲突：旧身份＋类别＋相关目标标识＋受控理由。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MigrationConflict {
    /// 冲突类别。
    pub category: ConflictCategory,
    /// 旧身份类别（v1_effect/v2_approval/legacy_turn/transcript 等）。
    pub legacy_kind: String,
    /// 旧身份值。
    pub legacy_id: String,
    /// 相关目标 Turn。
    pub target_turn_id: Option<TurnId>,
    /// 相关目标 Run。
    pub target_run_id: Option<RunId>,
    /// 受控理由，不含正文/参数/路径。
    pub reason: String,
}

/// 一个旧 Turn 的身份链接结果（内核 Turn 必派生，Run 仅在已接纳时已知）。
#[derive(Clone, Debug)]
pub struct TurnLink {
    /// 派生的内核 Turn。
    pub kernel_turn: TurnId,
    /// 已登记的内核 Run（宿主未接纳时为空，不伪造）。
    pub kernel_run: Option<RunId>,
}

/// 审批终态的归一化类别（遗留与内核在同一类别下比较）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalCategory {
    /// 尚未得到可验证答复，不能作为执行许可。
    Pending,
    /// 请求已获批准；迁移时仍须核验许可绑定和消费状态。
    Approved,
    /// 用户明确拒绝请求。
    Denied,
    /// 请求已由调用方或宿主取消。
    Cancelled,
    /// 请求已超过其持久化截止时间。
    Expired,
    /// 先前授予的权限已被撤销。
    Revoked,
}

fn legacy_approval_category(state: LegacyApprovalState) -> ApprovalCategory {
    match state {
        LegacyApprovalState::Pending => ApprovalCategory::Pending,
        LegacyApprovalState::Approved => ApprovalCategory::Approved,
        LegacyApprovalState::Denied => ApprovalCategory::Denied,
        LegacyApprovalState::Cancelled => ApprovalCategory::Cancelled,
        LegacyApprovalState::Expired => ApprovalCategory::Expired,
    }
}

fn kernel_approval_category(resolution: &ApprovalResolution) -> ApprovalCategory {
    match resolution {
        ApprovalResolution::Pending => ApprovalCategory::Pending,
        ApprovalResolution::Approved(_) => ApprovalCategory::Approved,
        ApprovalResolution::Denied => ApprovalCategory::Denied,
        ApprovalResolution::Expired => ApprovalCategory::Expired,
        ApprovalResolution::Cancelled => ApprovalCategory::Cancelled,
        ApprovalResolution::Revoked => ApprovalCategory::Revoked,
    }
}

/// 遗留 Turn 状态 → 归一化终态；非终态为空（不伪造终态）。
fn legacy_terminal(state: TurnState) -> Option<TerminalCategory> {
    match state {
        TurnState::Completed => Some(TerminalCategory::Completed),
        TurnState::Failed => Some(TerminalCategory::Failed),
        TurnState::Cancelled => Some(TerminalCategory::Cancelled),
        _ => None,
    }
}

/// 一个 Turn 写域的内核事实索引（只读投影）。
pub struct KernelTurnIndex {
    /// approval_id → call_id（ApprovalPending 事实）。
    pub approval_calls: BTreeMap<String, String>,
    /// approval_id → 终态类别（ApprovalResolved 事实）。
    pub approval_resolutions: BTreeMap<String, ApprovalCategory>,
    /// 仍在等待的审批（WaitingExternal 事实）。
    pub waiting_approvals: BTreeSet<String>,
    /// (Run, 终态类别)（RunTerminal 事实）。
    pub terminals: Vec<(RunId, TerminalCategory)>,
    /// call_id → 结果摘要（ToolOutcomeCommitted 事实）。
    pub outcome_digests: BTreeMap<String, String>,
}

impl KernelTurnIndex {
    /// 从已提交事实构建索引。
    pub fn build(facts: &[core_contracts::agent_kernel::FactEnvelope]) -> Self {
        let mut index = Self {
            approval_calls: BTreeMap::new(),
            approval_resolutions: BTreeMap::new(),
            waiting_approvals: BTreeSet::new(),
            terminals: Vec::new(),
            outcome_digests: BTreeMap::new(),
        };
        for envelope in facts {
            match &envelope.fact {
                DurableFact::ApprovalPending { approval } => {
                    index.approval_calls.insert(
                        approval.approval_id.as_str().to_owned(),
                        approval.call_id.as_str().to_owned(),
                    );
                }
                DurableFact::ApprovalResolved {
                    approval_id,
                    resolution,
                } => {
                    index.approval_resolutions.insert(
                        approval_id.as_str().to_owned(),
                        kernel_approval_category(resolution),
                    );
                }
                DurableFact::WaitingExternal { approval_id } => {
                    index
                        .waiting_approvals
                        .insert(approval_id.as_str().to_owned());
                }
                DurableFact::RunTerminal { terminal } => {
                    index
                        .terminals
                        .push((envelope.run_id.clone(), terminal_from_kernel(*terminal)));
                }
                DurableFact::ToolOutcomeCommitted {
                    call_id,
                    result_digest,
                    ..
                } => {
                    index
                        .outcome_digests
                        .insert(call_id.as_str().to_owned(), result_digest.value.clone());
                }
                _ => {}
            }
        }
        index
    }
}

/// 检测遗留事实包与内核已提交事实的冲突；不修改任何输入。
pub fn detect(
    bundle: &LegacyFactBundle,
    links: &BTreeMap<String, TurnLink>,
    kernel: &KernelFactSnapshot,
) -> Vec<MigrationConflict> {
    let mut conflicts = Vec::new();
    let link_for = |legacy_turn: &str| -> (Option<TurnId>, Option<RunId>) {
        match links.get(legacy_turn) {
            Some(link) => (Some(link.kernel_turn.clone()), link.kernel_run.clone()),
            None => (None, None),
        }
    };

    // 1) 检查点证据可读性与等待版本绑定。
    for checkpoint in &bundle.checkpoints {
        let (turn, run) = link_for(&checkpoint.legacy_turn_id);
        if !checkpoint.readable {
            conflicts.push(MigrationConflict {
                category: ConflictCategory::EvidenceUnreadable,
                legacy_kind: "v1_checkpoint".to_owned(),
                legacy_id: checkpoint.checkpoint_id.clone(),
                target_turn_id: turn,
                target_run_id: run,
                reason: "sealed checkpoint content is unreadable; automatic resume is forbidden"
                    .to_owned(),
            });
            continue;
        }
        if let Some(pause_version) = checkpoint.seal_pause_version
            && pause_version != checkpoint.waiting_version
        {
            conflicts.push(MigrationConflict {
                category: ConflictCategory::CheckpointBindingConflict,
                legacy_kind: "v1_checkpoint".to_owned(),
                legacy_id: checkpoint.checkpoint_id.clone(),
                target_turn_id: turn,
                target_run_id: run,
                reason: "sealed waiting version differs from the durable checkpoint record"
                    .to_owned(),
            });
        }
    }

    // 2) 同一幂等键的重复副作用（一个审批只允许一次调用接纳）。
    let mut by_idempotency: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for effect in &bundle.effects {
        by_idempotency
            .entry(effect.idempotency_key.as_str())
            .or_default()
            .insert(effect.invocation_id.as_str());
    }
    for (key, invocations) in &by_idempotency {
        if invocations.len() > 1 {
            let (turn, run) = bundle
                .effects
                .iter()
                .find(|effect| effect.idempotency_key == *key)
                .map(|effect| link_for(&effect.legacy_turn_id))
                .unwrap_or((None, None));
            conflicts.push(MigrationConflict {
                category: ConflictCategory::DuplicateSideEffect,
                legacy_kind: "v1_effect".to_owned(),
                legacy_id: (*key).to_owned(),
                target_turn_id: turn,
                target_run_id: run,
                reason: "one idempotency key admitted multiple distinct invocations".to_owned(),
            });
        }
    }

    // 3) 逐旧 Turn 与内核已提交事实核对审批/终态/结果。
    let mut indexes: BTreeMap<String, KernelTurnIndex> = BTreeMap::new();
    for (legacy_turn, link) in links {
        let index = KernelTurnIndex::build(kernel.facts_for(&link.kernel_turn));
        indexes.insert(legacy_turn.clone(), index);
    }

    for approval in &bundle.approvals {
        let (turn, run) = link_for(&approval.legacy_turn_id);
        let Some(index) = indexes.get(&approval.legacy_turn_id) else {
            continue;
        };
        if let Some(kernel_category) = index.approval_resolutions.get(&approval.approval_id) {
            let legacy_category = legacy_approval_category(approval.state);
            if *kernel_category != legacy_category {
                conflicts.push(MigrationConflict {
                    category: ConflictCategory::ApprovalStateConflict,
                    legacy_kind: "v2_approval".to_owned(),
                    legacy_id: approval.approval_id.clone(),
                    target_turn_id: turn,
                    target_run_id: run,
                    reason: "legacy approval state contradicts the kernel resolved fact".to_owned(),
                });
            }
        }
    }

    for turn_fact in &bundle.turns {
        let (turn, run) = link_for(&turn_fact.legacy_turn_id);
        let Some(index) = indexes.get(&turn_fact.legacy_turn_id) else {
            continue;
        };
        let relevant: Vec<TerminalCategory> = index
            .terminals
            .iter()
            .filter(|(run_id, _)| match &run {
                Some(expected) => run_id == expected,
                None => true,
            })
            .map(|(_, category)| *category)
            .collect();
        if relevant.is_empty() {
            continue;
        }
        match legacy_terminal(turn_fact.state) {
            Some(legacy) if relevant.iter().all(|kernel| *kernel == legacy) => {}
            _ => conflicts.push(MigrationConflict {
                category: ConflictCategory::TerminalConflict,
                legacy_kind: "legacy_turn".to_owned(),
                legacy_id: turn_fact.legacy_turn_id.clone(),
                target_turn_id: turn,
                target_run_id: run,
                reason: "legacy turn terminal state contradicts the kernel terminal fact"
                    .to_owned(),
            }),
        }
    }

    // 4) 遗留已确认副作用与内核已提交结果核对（经审批→调用链接）。
    for effect in &bundle.effects {
        if effect.state != LegacyEffectState::Confirmed {
            continue;
        }
        let (turn, run) = link_for(&effect.legacy_turn_id);
        let Some(index) = indexes.get(&effect.legacy_turn_id) else {
            continue;
        };
        let Some(call_id) = index.approval_calls.get(&effect.idempotency_key) else {
            continue;
        };
        let Some(kernel_digest) = index.outcome_digests.get(call_id) else {
            continue;
        };
        if effect.reference_digest.as_deref() != Some(kernel_digest.as_str()) {
            conflicts.push(MigrationConflict {
                category: ConflictCategory::DuplicateSideEffect,
                legacy_kind: "v1_effect".to_owned(),
                legacy_id: effect.invocation_id.clone(),
                target_turn_id: turn,
                target_run_id: run,
                reason: "legacy confirmed effect differs from the kernel committed outcome"
                    .to_owned(),
            });
        }
    }

    conflicts
}
