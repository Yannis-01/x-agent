//! LlmRuntimeApi 结果到 AgentKernel 纯数据契约的归一化映射。
//!
//! 错误映射保持受控诊断：不携带上游原始正文、凭据、URI 或本机路径。
//! 完整回复来自 Provider 终态，不由增量拼接替代。

use agent_runtime_contracts::agent_kernel::{ModelFinish, ModelReply as KernelReply};
use core_contracts::agent_kernel::{
    CallId, KernelError, KernelErrorCode, ModelBlock as KernelBlock, RetryHint, RunId,
    ToolCallIntent, UsageSnapshot,
};
use model_access_contracts::inference::{
    CallFailure, ContentBlock, CoreError, INVALID_PREPARED_CALL, ModelReply as WireReply,
    StopReason,
};

use super::wire_gate::{GATE_AUDIT_UNAVAILABLE, GATE_MODEL_REQUEST_CHANGED};

/// 准备阶段 CoreError 到稳定 KernelError 的映射。
pub fn map_core_error(error: CoreError) -> KernelError {
    let (code, message) = match error {
        CoreError::Unavailable { code } => (
            KernelErrorCode::Unavailable,
            format!("model runtime unavailable ({code})"),
        ),
        CoreError::InvalidConfig => (
            KernelErrorCode::InvalidInput,
            "invalid model configuration".to_owned(),
        ),
        CoreError::DuplicateRoute => (
            KernelErrorCode::Internal,
            "duplicate model route or protocol profile".to_owned(),
        ),
        CoreError::Cancelled => (
            KernelErrorCode::Cancelled,
            "model call cancelled".to_owned(),
        ),
        CoreError::Timeout => (
            KernelErrorCode::DeadlineExceeded,
            "model call timed out".to_owned(),
        ),
        CoreError::PermissionDenied => (
            KernelErrorCode::Unavailable,
            "model call not permitted".to_owned(),
        ),
        _ => (
            KernelErrorCode::Unavailable,
            "model runtime unavailable".to_owned(),
        ),
    };
    KernelError::new(code, message)
}

/// 分发终态 CallFailure 到稳定 KernelError 的映射。
///
/// 收口拒绝（观测后摘要不一致、审计不可用）与一次性分发冲突使用
/// 专用错误码；其余按归一类别映射。retry_hint 只是诊断提示，
/// 不越过曝光、工具状态或屏障检查。
pub fn map_call_failure(failure: CallFailure, run_id: Option<&RunId>) -> KernelError {
    let code = match failure.error_code.as_deref() {
        Some(INVALID_PREPARED_CALL) => KernelErrorCode::CallAlreadyDispatched,
        Some(GATE_MODEL_REQUEST_CHANGED) => KernelErrorCode::ModelRequestChanged,
        Some(GATE_AUDIT_UNAVAILABLE) => KernelErrorCode::AuditUnavailable,
        _ => match failure.category {
            core_contracts::ErrorCategory::Cancelled => KernelErrorCode::Cancelled,
            core_contracts::ErrorCategory::Timeout => KernelErrorCode::DeadlineExceeded,
            core_contracts::ErrorCategory::RateLimited => KernelErrorCode::ResourceExhausted,
            core_contracts::ErrorCategory::QueueFull => KernelErrorCode::QueueFull,
            core_contracts::ErrorCategory::ResourceExhausted => KernelErrorCode::ResourceExhausted,
            core_contracts::ErrorCategory::Validation => KernelErrorCode::InvalidInput,
            core_contracts::ErrorCategory::Conflict => KernelErrorCode::IdempotencyConflict,
            core_contracts::ErrorCategory::Internal => KernelErrorCode::Internal,
            _ => KernelErrorCode::Unavailable,
        },
    };
    let label = failure
        .error_code
        .as_deref()
        .unwrap_or_else(|| failure.category.code());
    let mut error = KernelError::new(code, format!("model call failed ({label})"));
    error.run_id = run_id.cloned();
    if failure.category == core_contracts::ErrorCategory::RateLimited {
        error.retry_hint = Some(RetryHint::Retryable);
    }
    error
}

/// Provider 停止原因到内核终态类别的映射。
pub fn map_finish(reason: StopReason) -> ModelFinish {
    match reason {
        StopReason::ToolUse => ModelFinish::ToolCalls,
        StopReason::MaxTokens => ModelFinish::Length,
        StopReason::Refusal | StopReason::ContextWindowExceeded => ModelFinish::Error,
        _ => ModelFinish::Stop,
    }
}

/// 内容块到内核正文块的映射；工具调用块进入意图，不冒充正文。
pub fn map_block(block: &ContentBlock) -> Option<KernelBlock> {
    match block {
        ContentBlock::Text { text, .. } => Some(KernelBlock::Text(text.clone())),
        ContentBlock::Thinking { thinking, .. } => Some(KernelBlock::Reasoning(thinking.clone())),
        _ => None,
    }
}

/// Provider 终态回复到内核完整回复的映射。
///
/// attempt_id 与 model_request_id 使用 prepare 冻结的逻辑分发标识
/// （内核 LoopDriver 按同一标识核对）；每次物理发送的 attempt 标识
/// 由 before_send 回执与曝光证据单独记录。
pub fn map_reply(
    reply: WireReply,
    model_request_id: &str,
    attempt_id: &core_contracts::agent_kernel::AttemptId,
) -> KernelReply {
    let content = reply.content.iter().filter_map(map_block).collect();
    let tool_calls = reply
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse {
                id, name, input, ..
            } => Some(ToolCallIntent {
                call_id: CallId::new(id.clone()),
                tool_name: name.clone(),
                arguments: input.clone(),
            }),
            _ => None,
        })
        .collect();
    KernelReply {
        model_request_id: model_request_id.to_owned(),
        attempt_id: attempt_id.clone(),
        content,
        tool_calls,
        usage: UsageSnapshot {
            input_tokens: reply.usage.input_tokens,
            output_tokens: reply.usage.output_tokens,
            total_tokens: reply
                .usage
                .input_tokens
                .saturating_add(reply.usage.output_tokens),
        },
        finish: map_finish(reply.finish),
        continuation: None,
    }
}
