//! AgentKernel 迁移协调器（PR-8 安全部分：只读导入，adapters_and_migration.md
//! 4.2/5/8.2 第 2 步）。
//!
//! 本模块只做只读导入：LegacyFactReader 读取 v2 遗留状态并规范化为遗留事实包，
//! 复用 PR-7 IdentityMap 建立 LegacyIdentityLink→kernel turn/run 映射，按水印
//! 幂等续读，对遗留与内核已提交事实的不一致登记 MigrationConflict，产出只读
//! 导入报告。严守边界：
//! - 不写内核 RunStore，不提交任何事实，不驱动模型/工具执行；
//! - 不切流、不退役 v2、不改公开协议（v2 仍是唯一权威）；
//! - 在途审批（Pending）标记需人工/resolve 续接，不伪造终态；
//! - 跨门未知（Unconfirmed）不改记 Cancelled，冲突不静默覆盖。
//!
//! 范围（最小可验证只读导入）：转录/检查点/副作用/审批四类来源以只读接缝
//! 接入；副作用提供真实 EffectLedger 只读扫描适配，转录与内核事实提供只读
//! 生产读取助手。Turn/检查点/审批的存活快照导出须先停顿旧写者（8.2 第 1 步），
//! 留待切流裁决；本 PR 以构造夹具验证规范化/链接/水印/冲突语义。
//! 旧 Turn→内核 Turn 的粒度（一个旧 Turn 是否拆多个 Run）待裁决，链接理由
//! 中显式标注；内核 Run 仅在宿主已接纳时经 IdentityMap 关联，不伪造 run_id。

pub mod conflict;
pub mod reader;
pub mod watermark;

pub use conflict::{ConflictCategory, KernelTurnIndex, MigrationConflict, TurnLink};
pub use reader::{
    DEFAULT_BATCH_LIMIT, EffectLedgerFactSource, EffectTargetIdentity, KernelFactSnapshot,
    LegacyApprovalRecord, LegacyApprovalSource, LegacyApprovalState, LegacyEffectRecord,
    LegacyEffectSource, LegacyEffectState, LegacyFactBundle, LegacyFactReader, LegacyMessageRole,
    LegacySources, LegacyTranscriptSource, LegacyTurnRecord, LegacyTurnSource, classify_replay,
    normalize_approval, normalize_checkpoint, normalize_effect, normalize_message, normalize_turn,
    read_kernel_facts, read_transcript_entries,
};
pub use watermark::{LegacySourceKind, Watermark, WatermarkCheck, WatermarkRegistry};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use codeagent_plugin_agent_kernel::digest;
use core_contracts::agent_kernel::{KernelError, KernelErrorCode, RunId};
use core_contracts::{SessionId, TurnId};
use serde::Serialize;

use super::host_adapter::{HostAdapterError, IdentityLink, IdentityMap, turn_id_for};

/// 迁移只读导入的稳定错误。
#[derive(Debug)]
pub enum MigrationError {
    /// 遗留来源或内核只读查询不可用。
    SourceUnavailable(String),
    /// 遗留证据不满足规范化前提（身份非法/内容不可投影）。
    InvalidEvidence(String),
    /// 身份链接层错误（透传 PR-7 宿主适配错误）。
    Identity(HostAdapterError),
    /// 内核契约错误（透传稳定错误码）。
    Kernel(KernelError),
}

impl From<HostAdapterError> for MigrationError {
    fn from(error: HostAdapterError) -> Self {
        Self::Identity(error)
    }
}

impl From<KernelError> for MigrationError {
    fn from(error: KernelError) -> Self {
        Self::Kernel(error)
    }
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SourceUnavailable(detail) => write!(formatter, "source unavailable: {detail}"),
            Self::InvalidEvidence(detail) => write!(formatter, "invalid legacy evidence: {detail}"),
            Self::Identity(error) => write!(formatter, "{error}"),
            Self::Kernel(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for MigrationError {}

/// 已导入计数（按规范化事实类别）。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ImportCounts {
    /// 转录消息条数。
    pub messages: u64,
    /// 持久 Turn 记录数。
    pub turns: u64,
    /// 检查点记录数。
    pub checkpoints: u64,
    /// 副作用记录数。
    pub effects: u64,
    /// 审批记录数。
    pub approvals: u64,
}

/// 一条在途审批的续接标记：不伪造终态，须人工/resolve 续接。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PendingApprovalRef {
    /// 保留同一公开审批标识。
    pub approval_id: String,
    /// 来源会话。
    pub session_id: String,
    /// 归属旧 Turn。
    pub legacy_turn_id: String,
    /// 关联的内核 Turn。
    pub target_turn_id: Option<TurnId>,
    /// 关联的内核 Run（未接纳时为空）。
    pub target_run_id: Option<RunId>,
    /// 恒为 true：在途审批需要人工/resolve 续接，导入不产生终态。
    pub needs_manual_resolve: bool,
    /// 内核侧是否已有同一审批的等待/待决事实。
    pub kernel_waiting: bool,
}

/// 只读导入报告：计数/身份链接/水印/冲突清单；不驱动执行。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ImportReport {
    /// 报告 schema 版本。
    pub schema_version: u32,
    /// 来源会话。
    pub session_id: String,
    /// 本次新导入计数。
    pub imported: ImportCounts,
    /// 幂等重读跳过计数。
    pub skipped_idempotent: u64,
    /// 本次新登记的身份链接。
    pub links: Vec<IdentityLink>,
    /// 会话当前全部水印。
    pub watermarks: Vec<Watermark>,
    /// 冲突清单（含同键异文与跨侧不一致）。
    pub conflicts: Vec<MigrationConflict>,
    /// 在途审批续接标记。
    pub pending_approvals: Vec<PendingApprovalRef>,
    /// 跨门未知的副作用调用标识（禁止改记 Cancelled）。
    pub unknown_effects: Vec<String>,
    /// 已确认副作用计数。
    pub confirmed_effects: u64,
    /// 有未发布证据的副作用计数。
    pub not_published_effects: u64,
    /// 任一冲突即阻止切流（本 PR 不执行切流，仅报告）。
    pub cutover_blocked: bool,
    /// 恒为 true：本导入只读，不写内核事实、不驱动执行。
    pub read_only: bool,
}

/// AgentKernel 迁移协调器（只读导入阶段）。
///
/// 复用 PR-7 IdentityMap 登记身份链接；水印进程内持有，重启后从来源重读
/// 并按同键同文幂等核对（8.3 再进入：重新读取来源并校验映射摘要）。
pub struct MigrationCoordinator {
    identity: Arc<IdentityMap>,
    reader: LegacyFactReader,
    watermarks: Mutex<WatermarkRegistry>,
}

impl MigrationCoordinator {
    /// 以共享身份登记簿与只读读取器构造。
    pub fn new(identity: Arc<IdentityMap>, reader: LegacyFactReader) -> Self {
        Self {
            identity,
            reader,
            watermarks: Mutex::new(WatermarkRegistry::new()),
        }
    }

    /// 共享身份登记簿（内部追溯读取）。
    pub fn identity(&self) -> &IdentityMap {
        &self.identity
    }

    fn lock(&self) -> Result<MutexGuard<'_, WatermarkRegistry>, MigrationError> {
        self.watermarks.lock().map_err(|_| {
            MigrationError::Kernel(KernelError::new(
                KernelErrorCode::Internal,
                "migration watermark registry lock is poisoned",
            ))
        })
    }

    /// 会话当前全部水印（只读）。
    pub fn watermarks_for_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<Watermark>, MigrationError> {
        Ok(self.lock()?.marks_for(session_id.as_str()))
    }

    /// 只读导入一个会话：规范化→身份链接→水印幂等→冲突检测→报告。
    ///
    /// 不写内核 RunStore，不写遗留存储，不驱动执行；冲突只登记不覆盖。
    pub fn import_session(
        &self,
        session_id: &SessionId,
        kernel: &KernelFactSnapshot,
    ) -> Result<ImportReport, MigrationError> {
        let session = session_id.as_str();
        let mut registry = self.lock()?;
        let after = registry.transcript_head(session);
        let bundle = self.reader.read_bundle(session, after)?;

        // 1) 身份链接：旧 Turn→内核 Turn 确定性派生；Run 仅关联已接纳者。
        let mut new_links = Vec::new();
        self.register_link(
            &mut new_links,
            IdentityLink {
                legacy_kind: "v2_session".to_owned(),
                legacy_id: session.to_owned(),
                turn_id: None,
                run_id: None,
                mapping_reason: "read-only import session inventory".to_owned(),
            },
        )?;
        let mut turn_links: BTreeMap<String, TurnLink> = BTreeMap::new();
        for turn in &bundle.turns {
            let prompt_key = turn
                .prompt_key
                .clone()
                .unwrap_or_else(|| format!("legacy-turn:{}", turn.legacy_turn_id));
            let kernel_turn = turn_id_for(session_id, &prompt_key)?;
            let kernel_run = self.identity.run_for_prompt(session_id, &prompt_key)?;
            turn_links.insert(
                turn.legacy_turn_id.clone(),
                TurnLink {
                    kernel_turn: kernel_turn.clone(),
                    kernel_run: kernel_run.clone(),
                },
            );
            self.register_link(
                &mut new_links,
                IdentityLink {
                    legacy_kind: "legacy_turn".to_owned(),
                    legacy_id: turn.legacy_turn_id.clone(),
                    turn_id: Some(kernel_turn.clone()),
                    run_id: kernel_run.clone(),
                    mapping_reason:
                        "legacy turn mapped by derived prompt identity; granularity pending cutover adjudication"
                            .to_owned(),
                },
            )?;
            if let Some(prompt_key) = &turn.prompt_key {
                self.register_link(
                    &mut new_links,
                    IdentityLink {
                        legacy_kind: "v2_prompt".to_owned(),
                        legacy_id: prompt_key.clone(),
                        turn_id: Some(kernel_turn.clone()),
                        run_id: kernel_run.clone(),
                        mapping_reason: "legacy prompt identity maps to the derived kernel turn"
                            .to_owned(),
                    },
                )?;
            }
            if let Some(legacy_run) = &turn.legacy_run_id {
                self.register_link(
                    &mut new_links,
                    IdentityLink {
                        legacy_kind: "v2_run".to_owned(),
                        legacy_id: legacy_run.clone(),
                        turn_id: Some(kernel_turn.clone()),
                        run_id: kernel_run.clone(),
                        mapping_reason:
                            "v2 run linked to the admitted kernel run when present; no kernel run fabricated"
                                .to_owned(),
                    },
                )?;
            }
        }
        for checkpoint in &bundle.checkpoints {
            let (turn, run) = link_target(&turn_links, &checkpoint.legacy_turn_id);
            self.register_link(
                &mut new_links,
                IdentityLink {
                    legacy_kind: "v1_checkpoint".to_owned(),
                    legacy_id: checkpoint.checkpoint_id.clone(),
                    turn_id: turn,
                    run_id: run,
                    mapping_reason: "sealed checkpoint linked to its legacy turn mapping"
                        .to_owned(),
                },
            )?;
        }
        for effect in &bundle.effects {
            let (turn, run) = link_target(&turn_links, &effect.legacy_turn_id);
            self.register_link(
                &mut new_links,
                IdentityLink {
                    legacy_kind: "v1_effect".to_owned(),
                    legacy_id: effect.invocation_id.clone(),
                    turn_id: turn,
                    run_id: run,
                    mapping_reason: "effect invocation linked to its legacy turn mapping"
                        .to_owned(),
                },
            )?;
        }
        for approval in &bundle.approvals {
            let (turn, run) = link_target(&turn_links, &approval.legacy_turn_id);
            self.register_link(
                &mut new_links,
                IdentityLink {
                    legacy_kind: "v2_approval".to_owned(),
                    legacy_id: approval.approval_id.clone(),
                    turn_id: turn,
                    run_id: run,
                    mapping_reason: "approval identity preserved for resolve continuation"
                        .to_owned(),
                },
            )?;
        }

        // 2) 水印：同键同文幂等跳过，同键异文冲突且保留原水印。
        let mut imported = ImportCounts::default();
        let mut skipped = 0u64;
        let mut conflicts = Vec::new();
        for message in &bundle.messages {
            let position = message.revision.to_string();
            let mark = Watermark {
                source_kind: LegacySourceKind::Transcript,
                session_id: session.to_owned(),
                position: position.clone(),
                content_digest: fact_digest(message)?,
                target_turn_id: None,
            };
            match registry.check_and_record(mark) {
                WatermarkCheck::New => bump(&mut imported.messages)?,
                WatermarkCheck::Idempotent => bump(&mut skipped)?,
                WatermarkCheck::Conflict => conflicts.push(same_key_conflict(
                    LegacySourceKind::Transcript,
                    &position,
                    None,
                    None,
                )),
            }
        }
        for turn in &bundle.turns {
            let (target, run) = link_target(&turn_links, &turn.legacy_turn_id);
            let mark = Watermark {
                source_kind: LegacySourceKind::Turn,
                session_id: session.to_owned(),
                position: turn.legacy_turn_id.clone(),
                content_digest: fact_digest(turn)?,
                target_turn_id: target.clone(),
            };
            match registry.check_and_record(mark) {
                WatermarkCheck::New => bump(&mut imported.turns)?,
                WatermarkCheck::Idempotent => bump(&mut skipped)?,
                WatermarkCheck::Conflict => conflicts.push(same_key_conflict(
                    LegacySourceKind::Turn,
                    &turn.legacy_turn_id,
                    target,
                    run,
                )),
            }
        }
        for checkpoint in &bundle.checkpoints {
            let (target, run) = link_target(&turn_links, &checkpoint.legacy_turn_id);
            let position = format!(
                "{}@{}",
                checkpoint.legacy_turn_id, checkpoint.waiting_version
            );
            let mark = Watermark {
                source_kind: LegacySourceKind::Checkpoint,
                session_id: session.to_owned(),
                position: position.clone(),
                content_digest: fact_digest(checkpoint)?,
                target_turn_id: target.clone(),
            };
            match registry.check_and_record(mark) {
                WatermarkCheck::New => bump(&mut imported.checkpoints)?,
                WatermarkCheck::Idempotent => bump(&mut skipped)?,
                WatermarkCheck::Conflict => conflicts.push(same_key_conflict(
                    LegacySourceKind::Checkpoint,
                    &position,
                    target,
                    run,
                )),
            }
        }
        for effect in &bundle.effects {
            let (target, run) = link_target(&turn_links, &effect.legacy_turn_id);
            let mark = Watermark {
                source_kind: LegacySourceKind::Effect,
                session_id: session.to_owned(),
                position: effect.invocation_id.clone(),
                content_digest: fact_digest(effect)?,
                target_turn_id: target.clone(),
            };
            match registry.check_and_record(mark) {
                WatermarkCheck::New => bump(&mut imported.effects)?,
                WatermarkCheck::Idempotent => bump(&mut skipped)?,
                WatermarkCheck::Conflict => conflicts.push(same_key_conflict(
                    LegacySourceKind::Effect,
                    &effect.invocation_id,
                    target,
                    run,
                )),
            }
        }
        for approval in &bundle.approvals {
            let (target, run) = link_target(&turn_links, &approval.legacy_turn_id);
            let mark = Watermark {
                source_kind: LegacySourceKind::Approval,
                session_id: session.to_owned(),
                position: approval.approval_id.clone(),
                content_digest: fact_digest(approval)?,
                target_turn_id: target.clone(),
            };
            match registry.check_and_record(mark) {
                WatermarkCheck::New => bump(&mut imported.approvals)?,
                WatermarkCheck::Idempotent => bump(&mut skipped)?,
                WatermarkCheck::Conflict => conflicts.push(same_key_conflict(
                    LegacySourceKind::Approval,
                    &approval.approval_id,
                    target,
                    run,
                )),
            }
        }

        // 3) 冲突检测：遗留与内核已提交事实不一致只登记，不覆盖。
        conflicts.extend(conflict::detect(&bundle, &turn_links, kernel));

        // 4) 在途审批与未知副作用：不伪造终态，不改记 Cancelled。
        let mut pending_approvals = Vec::new();
        for approval in &bundle.approvals {
            if approval.state != LegacyApprovalState::Pending {
                continue;
            }
            let link = turn_links.get(&approval.legacy_turn_id);
            let kernel_waiting = link
                .map(|entry| {
                    let index =
                        conflict::KernelTurnIndex::build(kernel.facts_for(&entry.kernel_turn));
                    index.waiting_approvals.contains(&approval.approval_id)
                        || index.approval_calls.contains_key(&approval.approval_id)
                })
                .unwrap_or(false);
            pending_approvals.push(PendingApprovalRef {
                approval_id: approval.approval_id.clone(),
                session_id: session.to_owned(),
                legacy_turn_id: approval.legacy_turn_id.clone(),
                target_turn_id: link.map(|entry| entry.kernel_turn.clone()),
                target_run_id: link.and_then(|entry| entry.kernel_run.clone()),
                needs_manual_resolve: true,
                kernel_waiting,
            });
        }
        let mut unknown_effects = Vec::new();
        let mut confirmed_effects = 0u64;
        let mut not_published_effects = 0u64;
        for effect in &bundle.effects {
            match effect.state {
                LegacyEffectState::Unconfirmed => {
                    unknown_effects.push(effect.invocation_id.clone())
                }
                LegacyEffectState::Confirmed => bump(&mut confirmed_effects)?,
                LegacyEffectState::NotPublished => bump(&mut not_published_effects)?,
            }
        }

        let cutover_blocked = !conflicts.is_empty();
        Ok(ImportReport {
            schema_version: 1,
            session_id: session.to_owned(),
            imported,
            skipped_idempotent: skipped,
            links: new_links,
            watermarks: registry.marks_for(session),
            conflicts,
            pending_approvals,
            unknown_effects,
            confirmed_effects,
            not_published_effects,
            cutover_blocked,
            read_only: true,
        })
    }

    /// 登记一条身份链接：已存在完全相同的链接时幂等跳过。
    fn register_link(
        &self,
        new_links: &mut Vec<IdentityLink>,
        link: IdentityLink,
    ) -> Result<(), MigrationError> {
        let exists = self.identity.has_link(
            &link.legacy_kind,
            &link.legacy_id,
            link.turn_id.as_ref(),
            link.run_id.as_ref(),
        )?;
        if !exists {
            self.identity.register_link(link.clone())?;
            new_links.push(link);
        }
        Ok(())
    }
}

/// 旧 Turn 的链接目标；未登记时为空（不伪造身份）。
fn link_target(
    links: &BTreeMap<String, TurnLink>,
    legacy_turn: &str,
) -> (Option<TurnId>, Option<RunId>) {
    match links.get(legacy_turn) {
        Some(link) => (Some(link.kernel_turn.clone()), link.kernel_run.clone()),
        None => (None, None),
    }
}

/// 规范化事实的内容摘要：规范 JSON 投影的 SHA-256。
fn fact_digest(fact: &impl Serialize) -> Result<String, MigrationError> {
    let projection = serde_json::to_value(fact)
        .map_err(|_| MigrationError::InvalidEvidence("legacy fact projection failed".to_owned()))?;
    let canonical = digest::canonical_json(&projection)?;
    Ok(digest::sha256_hex(canonical.as_bytes()))
}

/// 计数器受控递增：溢出按内部错误拒绝，不回绕。
fn bump(counter: &mut u64) -> Result<(), MigrationError> {
    *counter = counter.checked_add(1).ok_or_else(|| {
        MigrationError::Kernel(KernelError::new(
            KernelErrorCode::Internal,
            "migration import counter overflow",
        ))
    })?;
    Ok(())
}

/// 来源类别的旧身份标签（冲突报告用）。
fn source_kind_label(kind: LegacySourceKind) -> &'static str {
    match kind {
        LegacySourceKind::Transcript => "transcript",
        LegacySourceKind::Turn => "legacy_turn",
        LegacySourceKind::Checkpoint => "v1_checkpoint",
        LegacySourceKind::Effect => "v1_effect",
        LegacySourceKind::Approval => "v2_approval",
    }
}

/// 同键异文冲突：保留原水印，不静默覆盖。
fn same_key_conflict(
    kind: LegacySourceKind,
    position: &str,
    turn: Option<TurnId>,
    run: Option<RunId>,
) -> MigrationConflict {
    MigrationConflict {
        category: ConflictCategory::SameKeyDifferentContent,
        legacy_kind: source_kind_label(kind).to_owned(),
        legacy_id: position.to_owned(),
        target_turn_id: turn,
        target_run_id: run,
        reason:
            "same source identity reimported with different content; original watermark preserved"
                .to_owned(),
    }
}
