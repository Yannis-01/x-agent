//! 默认 ContextAssembler：只读已提交历史＋当前输入＋固定工具目录。
//!
//! 不注入品牌文案、不访问产品数据库、不发起额外模型请求。输出保留每个已发起
//! call 的持久结果（含 Denied、Cancelled、OutcomeUnknown），不改写历史。
//! 替换装配器的输出由内核 AssemblyValidator 按同一契约校验（见 driver）。

use std::sync::Arc;

use agent_core_spec::agent_kernel::{
    AssembleRequest, AssembledContext, ContextAssembler, ContextMessage, RunStore,
};
use agent_core_spec::agent_kernel::{
    DurableFact, KernelError, KernelErrorCode, ModelBlock, ToolOutcome,
};
use futures_util::future::BoxFuture;

use super::view::read_history_filtered;

/// 内核默认装配器：持有 RunStore 只读端口。
pub struct DefaultContextAssembler {
    store: Arc<dyn RunStore>,
}

impl DefaultContextAssembler {
    /// 以 RunStore 只读端口构造默认装配器。
    pub fn new(store: Arc<dyn RunStore>) -> Self {
        Self { store }
    }
}

/// 把一个持久结果投影为工具消息文本（不泄漏凭据；正文仅进入模型上下文）。
fn outcome_text(outcome: &ToolOutcome) -> String {
    match outcome {
        ToolOutcome::Succeeded(data) => data
            .content
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| data.content.to_string()),
        ToolOutcome::Failed(data) => format!("tool failed: {}", data.message),
        ToolOutcome::Denied(data) => format!("tool denied: {:?}", data.reason),
        ToolOutcome::Cancelled(data) => format!("tool cancelled: {}", data.reason),
        ToolOutcome::OutcomeUnknown(data) => {
            format!(
                "tool outcome unknown ({}); awaits reconciliation",
                data.reason
            )
        }
    }
}

impl DefaultContextAssembler {
    /// Extends an already confirmed conversation prefix with the current Run's
    /// committed messages. Its prefix ends at input confirmation, before this
    /// Run can commit any replies. Earlier Run messages in the same Turn are
    /// already represented by the host's conversation history.
    pub async fn assemble_with_confirmed_prefix(
        &self,
        request: AssembleRequest,
        messages: Vec<ContextMessage>,
    ) -> Result<AssembledContext, KernelError> {
        self.assemble_messages(request, messages, true).await
    }

    async fn assemble_messages(
        &self,
        request: AssembleRequest,
        mut messages: Vec<ContextMessage>,
        confirmed_prefix: bool,
    ) -> Result<AssembledContext, KernelError> {
        let facts = read_history_filtered(self.store.as_ref(), &request.turn_id, None).await?;
        let mut referenced_facts = Vec::new();
        let mut call_outcomes = Vec::new();
        for envelope in &facts {
            referenced_facts.push(envelope.fact_id.clone());
            let include = !confirmed_prefix || envelope.run_id == request.run_id;
            match &envelope.fact {
                DurableFact::ModelResponseCommitted {
                    content,
                    tool_calls,
                    ..
                } if include => {
                    let mut content = content.clone();
                    content.extend(tool_calls.iter().map(|call| ModelBlock::Content(
                        agent_core_spec::agent_kernel::ModelContent::new("tool_use", serde_json::json!({
                            "type": "tool_use", "id": call.call_id.as_str(), "name": call.tool_name, "input": call.arguments,
                        }))
                    )));
                    messages.push(ContextMessage {
                        role: "assistant".to_string(),
                        content,
                    });
                }
                DurableFact::ToolOutcomeCommitted {
                    call_id, outcome, ..
                } => {
                    // The validation and pre-send barrier still require the
                    // committed outcome of every call in the Turn.
                    call_outcomes.push((call_id.clone(), outcome.clone()));
                    if include {
                        messages.push(ContextMessage {
                            role: "tool".to_string(),
                            content: vec![ModelBlock::Content(
                                agent_core_spec::agent_kernel::ModelContent::new("tool_result", serde_json::json!({
                                    "type": "tool_result", "tool_use_id": call_id.as_str(),
                                    "content": outcome_text(outcome), "is_error": !matches!(outcome, ToolOutcome::Succeeded(_)),
                                }))
                            )],
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(AssembledContext {
            source_revision: request.source_revision,
            referenced_facts,
            messages,
            tool_catalog_digest: request.binding.tool_catalog_digest.clone(),
            call_outcomes,
        })
    }
}

impl ContextAssembler for DefaultContextAssembler {
    fn assemble<'a>(
        &'a self,
        request: AssembleRequest,
    ) -> BoxFuture<'a, Result<AssembledContext, KernelError>> {
        Box::pin(async move {
            let mut messages = Vec::new();
            messages.try_reserve(1).map_err(|_| {
                KernelError::new(
                    KernelErrorCode::ResourceExhausted,
                    "unable to allocate the context projection",
                )
            })?;
            messages.push(ContextMessage {
                role: "user".to_string(),
                content: vec![ModelBlock::Text(request.input.clone())],
            });
            self.assemble_messages(request, messages, false).await
        })
    }
}
