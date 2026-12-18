//! 事实提交后的版本化、默认拒绝的纯投影（contract_freeze.md 3.6/3.7）。
//!
//! 对源事实按固定 `projection_version` 计算 `Suppress`／`Publish`：只有 freeze 3.7
//! 中映射到已登记公开类型、且能用真实白名单字段表达的行才 Publish；未登记或字段
//! 条件不满足的行一律 Suppress，不写 journal。投影不发明事件名，不伪造必填占位值，
//! 不公开 grant／permit／fence／subject 秘密／认证材料／原始堆栈。
//!
//! 待登记项（需设计裁决，见 PR-5 报告）：
//! 工具卡片仅公开名称、标识、时间与状态，不复制工具参数和正文。
//! OutcomeUnknown 的逐字段登记、各公开对象的独立 business revision。

use agent_runtime_contracts::agent_kernel::PublicFactProjection;
use core_contracts::agent_kernel::{
    ApprovalResolution, DurableFact, FactEnvelope, FactKind, KernelError, ModelBlock, RunTerminal,
    ToolOutcome,
};

/// 固定的公开投影版本；同一源事实重试使用同一版本与字段集合。
pub const PROJECTION_VERSION: &str = "agent_kernel.public_projection.v2";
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
                | "session.error"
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
                let key = format!("turn:{}", envelope.turn_id.as_str());
                let mut payload = serde_json::json!({
                    "reason": reason, "turnID": envelope.turn_id.as_str(), "runID": envelope.run_id.as_str(),
                });
                let mut events = Vec::new();
                if reason == "failed" {
                    let (code, message) = if matches!(terminal, RunTerminal::BudgetExceeded) {
                        (
                            "RUN_BUDGET_EXCEEDED",
                            "The agent reached its configured execution limit.",
                        )
                    } else {
                        (
                            "AGENT_RUN_FAILED",
                            "The request failed before completion. Check the model connection and output limit, then retry.",
                        )
                    };
                    let error = serde_json::json!({"name":"UnknownError","error_code":code,"data":{"message":message}});
                    payload["error"] = error.clone();
                    events.push(self.projection(envelope, "session.error", &key, serde_json::json!({"error":error,"result":"error","retry":false,"final":true})));
                }
                events.push(self.projection(envelope, "session.completed", &key, payload));
                return Ok(ProjectionOutcome::Publish(events));
            }
            DurableFact::ModelResponseCommitted {
                content,
                tool_calls,
                ..
            } => {
                let text = content
                    .iter()
                    .filter_map(|block| match block {
                        ModelBlock::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                if text.is_empty() && tool_calls.is_empty() {
                    return Ok(ProjectionOutcome::Suppress);
                }
                let message_id = transcript_message_id(envelope)?;
                let time = millis(envelope)?;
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
                let mut parts = vec![message];
                if !text.is_empty() {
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
                    parts.push(part);
                }
                for call in tool_calls {
                    let index = parts.len() - 1;
                    parts.push(self.tool_part(
                        envelope,
                        &message_id,
                        index,
                        &call.tool_name,
                        call.call_id.as_str(),
                        time,
                        time,
                        "pending",
                    ));
                }
                return Ok(ProjectionOutcome::Publish(parts));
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
            // 未登记／内部事实默认 Suppress。
            _ => None,
        };
        Ok(match projection {
            Some(projection) => ProjectionOutcome::Publish(vec![projection]),
            None => ProjectionOutcome::Suppress,
        })
    }

    // Resolve the owning assistant message from the same Run on both the live
    // and replay paths. A process-local call index would be lost on restart.
    pub(crate) async fn project_stored(
        &self,
        envelope: &FactEnvelope,
        store: &dyn agent_runtime_contracts::agent_kernel::RunStore,
    ) -> Result<ProjectionOutcome, KernelError> {
        use agent_runtime_contracts::agent_kernel::HistoryQuery;
        let (id, status) = match &envelope.fact {
            DurableFact::ExecutionPermitted { permit } => (&permit.call_id, "running"),
            DurableFact::ToolOutcomeCommitted {
                call_id, outcome, ..
            } => (
                call_id,
                match outcome {
                    ToolOutcome::Succeeded(_) => "completed",
                    ToolOutcome::OutcomeUnknown(_) => return Ok(ProjectionOutcome::Suppress),
                    _ => "error",
                },
            ),
            _ => return self.project(envelope),
        };
        let mut after = None;
        loop {
            let page = store
                .history(HistoryQuery {
                    turn_id: envelope.turn_id.clone(),
                    run_id: Some(envelope.run_id.clone()),
                    after_commit_seq: after,
                    limit: 64,
                })
                .await?;
            for source in &page.facts {
                if source.commit_seq.0 >= envelope.commit_seq.0 {
                    return Ok(ProjectionOutcome::Suppress);
                }
                let DurableFact::ModelResponseCommitted {
                    content,
                    tool_calls,
                    ..
                } = &source.fact
                else {
                    continue;
                };
                if let Some(index) = tool_calls.iter().position(|call| &call.call_id == id) {
                    let has_text = content
                        .iter()
                        .any(|b| matches!(b,ModelBlock::Text(t) if !t.is_empty()));
                    let part = self.tool_part(
                        envelope,
                        &transcript_message_id(source)?,
                        index + usize::from(has_text),
                        &tool_calls[index].tool_name,
                        id.as_str(),
                        millis(source)?,
                        millis(envelope)?,
                        status,
                    );
                    return Ok(ProjectionOutcome::Publish(vec![part]));
                }
            }
            let Some(next) = page.next else {
                return Ok(ProjectionOutcome::Suppress);
            };
            after = Some(next);
        }
    }

    fn tool_part(
        &self,
        envelope: &FactEnvelope,
        message_id: &str,
        index: usize,
        name: &str,
        id: &str,
        start: i64,
        time: i64,
        status: &str,
    ) -> PublicFactProjection {
        use serde_json::json;
        let state = match status {
            "pending" => json!({"status":status,"input":{},"raw":""}),
            "running" => json!({"status":status,"input":{},"time":{"start":start}}),
            "completed" => {
                json!({"status":status,"input":{},"title":name,"output":"","metadata":{},"time":{"start":start,"end":time}})
            }
            _ => {
                json!({"status":"error","input":{},"error":"Tool call did not complete","time":{"start":start,"end":time}})
            }
        };
        self.projection(envelope,"message.part.updated",&format!("message:{message_id}:part:{index}"), json!({
            "time":time,"part":{"id":format!("{message_id}-{index}"),"messageID":message_id,"type":"tool","callID":id,"tool":name,"state":state}
        }))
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

fn millis(fact: &FactEnvelope) -> Result<i64, KernelError> {
    chrono::DateTime::parse_from_rfc3339(&fact.occurred_at.0)
        .map(|value| value.timestamp_millis())
        .map_err(|_| {
            KernelError::new(
                core_contracts::agent_kernel::KernelErrorCode::InvalidInput,
                "invalid fact time",
            )
        })
}
