//! 事实提交后的版本化、默认拒绝的纯投影（contract_freeze.md 3.6/3.7）。
//!
//! 对源事实按固定 `projection_version` 计算 `Suppress`／`Publish`：只有 freeze 3.7
//! 中映射到已登记公开类型、且能用真实白名单字段表达的行才 Publish；未登记或字段
//! 条件不满足的行一律 Suppress，不写 journal。投影不发明事件名，不伪造必填占位值，
//! 不公开 grant／permit／fence／subject 秘密／认证材料／原始堆栈。
//!
//! 待登记项（需设计裁决，见 PR-5 报告）：
//! message.part.updated 的 call_id→partID 稳定映射与 input/raw 隐私白名单、
//! OutcomeUnknown 的逐字段登记、各公开对象的独立 business revision。

use agent_runtime_contracts::agent_kernel::PublicFactProjection;
use core_contracts::agent_kernel::{
    ApprovalResolution, DurableFact, FactEnvelope, FactKind, KernelError, ModelBlock, RunTerminal,
    ToolOutcome,
};

/// 固定的公开投影版本；同一源事实重试使用同一版本与字段集合。
pub const PROJECTION_VERSION: &str = "agent_kernel.public_projection.v1";
/// 公开投影摘要域（contract_freeze.md 3.8 步骤 3）。
pub const PUBLIC_EVENT_DOMAIN: &str = "agent_kernel.public_event.v1";

/// Stable message identity shared by the live event stream and transcript export.
pub fn transcript_message_id(fact: &FactEnvelope) -> Result<String, KernelError> {
    message_id(&fact.turn_id, &fact.fact_id)
}

pub(super) fn message_id(
    turn: &core_contracts::TurnId,
    fact: &core_contracts::agent_kernel::FactId,
) -> Result<String, KernelError> {
    let identity = crate::digest::domain_digest(
        "agent_kernel.host.transcript_source.v1",
        crate::digest::CANDIDATE_SCHEMA_VERSION,
        &serde_json::json!({ "turn_id": turn, "fact_id": fact }),
    )?;
    Ok(format!("kernel-fact-{}", identity.value))
}

/// 投影结果：默认拒绝，只有白名单行生成公开投影。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectionOutcome {
    /// 只用于恢复／安全／审计，不生成公开业务事件。
    Suppress,
    /// 按顺序发布同一事实的所有投影，全部保存后才推进检查点。
    Publish(Vec<PublicFactProjection>),
}

/// 白名单投影器：固定 projection_version，逐行匹配 freeze 3.7 已登记公开类型。
#[derive(Clone, Debug, Default)]
pub struct FactProjector {
    _private: (),
}

impl FactProjector {
    /// 创建固定版本的白名单投影器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 固定投影版本。
    pub fn projection_version(&self) -> &'static str {
        PROJECTION_VERSION
    }

    /// 该公开事件类型是否已在白名单登记（生产 EventSink 的二次闸门）。
    pub fn is_registered(&self, event_type: &str) -> bool {
        matches!(
            event_type,
            "session.completed"
                | "permission.asked"
                | "permission.replied"
                | "permission.timeout"
                | "message.updated"
                | "message.part.updated"
        )
    }

    /// 对一条已提交源事实计算 Suppress／Publish。
    pub fn project(&self, envelope: &FactEnvelope) -> Result<ProjectionOutcome, KernelError> {
        let fact = &envelope.fact;
        let projection = match fact {
            DurableFact::RunTerminal { terminal } => {
                let reason = match terminal {
                    RunTerminal::Completed => "completed",
                    RunTerminal::Failed | RunTerminal::BudgetExceeded => "failed",
                    RunTerminal::Cancelled => "aborted",
                };
                Some(self.projection(
                    envelope,
                    "session.completed",
                    &format!("turn:{}", envelope.turn_id.as_str()),
                    serde_json::json!({
                        "reason": reason,
                        "turnID": envelope.turn_id.as_str(),
                        "runID": envelope.run_id.as_str(),
                    }),
                ))
            }
            DurableFact::ModelResponseCommitted { content, .. } => {
                let text = content
                    .iter()
                    .filter_map(|block| match block {
                        ModelBlock::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                if text.is_empty() {
                    return Ok(ProjectionOutcome::Suppress);
                }
                let message_id = transcript_message_id(envelope)?;
                let time = chrono::DateTime::parse_from_rfc3339(&envelope.occurred_at.0)
                    .map_err(|_| {
                        KernelError::new(
                            core_contracts::agent_kernel::KernelErrorCode::InvalidInput,
                            "invalid model response time",
                        )
                    })?
                    .timestamp_millis();
                // Clients bind text to its user parent when the part arrives.
                let message = self.projection(
                    envelope,
                    "message.updated",
                    &format!("message:{message_id}"),
                    serde_json::json!({"info": {
                        "id": message_id, "role": "assistant",
                        "time": {"created": time, "completed": time}, "finish": "completed",
                    }}),
                );
                let part = self.projection(
                    envelope,
                    "message.part.updated",
                    &format!("message:{message_id}:part:0"),
                    serde_json::json!({
                        "part": {"id": format!("{message_id}-0"), "messageID": message_id,
                            "type": "text", "text": text},
                        "time": time,
                    }),
                );
                return Ok(ProjectionOutcome::Publish(vec![message, part]));
            }
            DurableFact::ApprovalPending { approval } => Some(self.projection(
                envelope,
                "permission.asked",
                &format!("approval:{}", approval.approval_id.as_str()),
                serde_json::json!({
                    // `id` 是宿主答复审批时使用的编号，与 `requestID` 相同：宿主的路由约定读取 `id`。
                    "id": approval.approval_id.as_str(),
                    "requestID": approval.approval_id.as_str(),
                    "callID": approval.call_id.as_str(),
                    "turnID": envelope.turn_id.as_str(),
                }),
            )),
            DurableFact::ApprovalResolved {
                approval_id,
                resolution,
            } => match resolution {
                ApprovalResolution::Approved(_) => Some(self.projection(
                    envelope,
                    "permission.replied",
                    &format!("approval:{}", approval_id.as_str()),
                    serde_json::json!({
                        "requestID": approval_id.as_str(),
                        "reply": "once",
                    }),
                )),
                ApprovalResolution::Denied | ApprovalResolution::Cancelled => {
                    Some(self.projection(
                        envelope,
                        "permission.replied",
                        &format!("approval:{}", approval_id.as_str()),
                        serde_json::json!({
                            "requestID": approval_id.as_str(),
                            "reply": "reject",
                        }),
                    ))
                }
                ApprovalResolution::Expired => Some(self.projection(
                    envelope,
                    "permission.timeout",
                    &format!("approval:{}", approval_id.as_str()),
                    serde_json::json!({ "requestID": approval_id.as_str() }),
                )),
                // Pending／Revoked／内部迁移默认 Suppress。
                _ => None,
            },
            DurableFact::ExecutionPermitted { permit } => Some(self.projection(
                envelope,
                "message.part.updated",
                &format!("call:{}", permit.call_id.as_str()),
                serde_json::json!({
                    "callID": permit.call_id.as_str(),
                    "state": "running",
                }),
            )),
            DurableFact::ToolOutcomeCommitted {
                call_id, outcome, ..
            } => match outcome {
                ToolOutcome::Succeeded(_) => Some(self.projection(
                    envelope,
                    "message.part.updated",
                    &format!("call:{}", call_id.as_str()),
                    serde_json::json!({ "callID": call_id.as_str(), "state": "completed" }),
                )),
                ToolOutcome::Failed(_) | ToolOutcome::Denied(_) | ToolOutcome::Cancelled(_) => {
                    Some(self.projection(
                        envelope,
                        "message.part.updated",
                        &format!("call:{}", call_id.as_str()),
                        serde_json::json!({ "callID": call_id.as_str(), "state": "error" }),
                    ))
                }
                // OutcomeUnknown 待逐字段登记，Suppress 并依赖业务查询。
                ToolOutcome::OutcomeUnknown(_) => None,
            },
            // 未登记／内部事实默认 Suppress。
            _ => None,
        };
        Ok(match projection {
            Some(projection) => ProjectionOutcome::Publish(vec![projection]),
            None => ProjectionOutcome::Suppress,
        })
    }

    fn projection(
        &self,
        envelope: &FactEnvelope,
        event_type: &str,
        object_key: &str,
        wire_payload: serde_json::Value,
    ) -> PublicFactProjection {
        PublicFactProjection {
            schema_version: 1,
            projection_version: PROJECTION_VERSION.to_string(),
            event_type: event_type.to_string(),
            object_key: object_key.to_string(),
            // 公开对象独立 revision 待登记；不拿 commit_seq／journal cursor 冒充。
            object_revision: None,
            source_turn_id: envelope.turn_id.clone(),
            source_run_id: envelope.run_id.clone(),
            source_fact_id: envelope.fact_id.clone(),
            source_commit_seq: envelope.commit_seq,
            wire_payload,
        }
    }
}

/// 源事实类别是否默认 Suppress（用于诊断与测试断言）。
pub fn kind_default_suppress(kind: FactKind) -> bool {
    matches!(
        kind,
        FactKind::RunAdmitted
            | FactKind::RunResumed
            | FactKind::CallPrepared
            | FactKind::WaitingExternal
            | FactKind::PreparationDeferred
            | FactKind::GrantConsumed
            | FactKind::OutcomeResolved
            | FactKind::CancelRequested
            | FactKind::RunSuperseded
    )
}
