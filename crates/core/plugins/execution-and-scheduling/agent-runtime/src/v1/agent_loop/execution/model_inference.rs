//! 在 AgentLoop 的文本消息、工具触发和模型调用契约之间投影。

use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelFailure,
    ModelReply, TextToolCall, TextToolFeedback,
};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallMetadata, CallParams, CallPurpose, ContentBlock, CoreError,
    MessageContent, ModelReply as InferenceReply, Role, SystemBlock,
};
use tool_execution_contracts::services::{TEXT_OPERATIONS, text_tool_name};

/// 将准备阶段的错误转换为内核错误。此时尚未取得上游用量回执。
pub(super) fn kernel_prepare_failure(error: CoreError) -> ModelFailure {
    match error {
        CoreError::InvalidConfig => ErrorCategory::Validation,
        CoreError::DuplicateRoute => ErrorCategory::Conflict,
        CoreError::Cancelled => ErrorCategory::Cancelled,
        CoreError::Timeout => ErrorCategory::Timeout,
        CoreError::PermissionDenied => ErrorCategory::PermissionDenied,
        _ => ErrorCategory::Unavailable,
    }
    .into()
}

/// 将有序的内核消息转换成主流程推理请求。开头的系统消息进入独立的系统提示块，
/// 后续的系统消息、检索上下文和工具反馈保留原顺序。请求同时携带剩余输出预算和取消令牌。
pub(super) fn turn_input(request: &KernelModelRequest<'_>, context: &CallContext) -> AdapterCall {
    let mut system = Vec::new();
    let mut messages = Vec::new();
    for message in request.messages {
        let text = |text: &str| MessageContent::Text(text.to_owned());
        let block = |block| MessageContent::Blocks(vec![block]);
        let (role, content) = match message {
            KernelMessage::System(text) if messages.is_empty() => {
                system.push(SystemBlock {
                    text: text.clone(),
                    cache_control: None,
                });
                continue;
            }
            KernelMessage::System(text) => (
                Role::User,
                block(ContentBlock::Extension {
                    block_type: "kernel.system".into(),
                    payload: serde_json::json!(text),
                }),
            ),
            KernelMessage::RetrievedContext(text) => (
                Role::User,
                block(ContentBlock::Extension {
                    block_type: "kernel.retrieved_context".into(),
                    payload: serde_json::json!(text),
                }),
            ),
            KernelMessage::User(value) => (Role::User, text(value)),
            KernelMessage::Assistant(value) => (Role::Assistant, text(value)),
            KernelMessage::ToolCall(call) => (
                Role::Assistant,
                block(ContentBlock::ToolUse {
                    id: call.call_id.clone(),
                    name: text_tool_name(call.operation).into(),
                    input: serde_json::json!({"text": call.text}),
                    caller: None,
                    cache_control: None,
                }),
            ),
            KernelMessage::ToolResult { call_id, feedback } => {
                let (content, denied) = match feedback {
                    TextToolFeedback::Completed(value) => (Some(text(value)), false),
                    TextToolFeedback::Denied => (None, true),
                };
                (
                    Role::User,
                    block(ContentBlock::ToolResult {
                        tool_use_id: call_id.clone(),
                        content,
                        is_error: Some(denied),
                        cache_control: None,
                    }),
                )
            }
        };
        messages.push(AdapterMessage { role, content });
    }
    let mut params = CallParams::default();
    params.max_tokens = u32::try_from(request.remaining_tokens).ok();
    let mut metadata = CallMetadata::default();
    metadata.legacy_event_sink = context.model_call_metadata().legacy_event_sink.clone();
    AdapterCall {
        messages,
        system,
        tools: Vec::new(),
        params,
        metadata,
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: context.cancellation_token.clone(),
    }
}

fn kernel_tool(
    id: String,
    name: &str,
    input: &serde_json::Value,
) -> Result<TextToolCall, ErrorCategory> {
    let operation = TEXT_OPERATIONS
        .iter()
        .copied()
        .find(|op| text_tool_name(*op) == name)
        .ok_or(ErrorCategory::Validation)?;
    let text = input
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("text"))
        .and_then(serde_json::Value::as_str)
        .ok_or(ErrorCategory::Validation)?;
    Ok(TextToolCall {
        call_id: id,
        operation,
        text: text.into(),
    })
}

/// 将模型终态回复转换成一个内核动作。当前文本内核接受单个文本块或单个受支持的工具请求。
/// 回复校验失败时，错误仍携带已确认的用量。
pub(super) fn kernel_reply(reply: InferenceReply) -> Result<ModelReply, ModelFailure> {
    let usage = reply.usage;
    let invalid_reply = |category| ModelFailure::from(category).with_usage(Some(usage));
    let [block] =
        <[_; 1]>::try_from(reply.content).map_err(|_| invalid_reply(ErrorCategory::Validation))?;
    let action = match block {
        ContentBlock::Text { text, .. } => ModelAction::Final(text),
        ContentBlock::ToolUse {
            id, name, input, ..
        } => ModelAction::TextTool(kernel_tool(id, &name, &input).map_err(invalid_reply)?),
        _ => return Err(invalid_reply(ErrorCategory::Validation)),
    };
    Ok(ModelReply { action, usage })
}
