//! Request and reply conversion for read-only Worker model providers.

use core_contracts::{
    ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelReply, ModelUsage,
};
use core_runtime_services::worker_host::{MAX_MODEL_INPUT_BYTES, MeasuredText};
use serde::Serialize;

const MAX_CONTEXT_BYTES: usize = 64 * 1024;

#[derive(Serialize)]
struct ModelInput<'a> {
    messages: &'a [KernelMessage],
    remaining_tokens: u64,
    remaining_cost_micros: u64,
}

pub fn encode(request: &KernelModelRequest<'_>) -> Result<Vec<u8>, ErrorCategory> {
    if request.messages.is_empty()
        || request.messages.iter().any(|message| {
            !matches!(
                message,
                KernelMessage::System(_)
                    | KernelMessage::User(_)
                    | KernelMessage::Assistant(_)
                    | KernelMessage::RetrievedContext(_)
            )
        })
    {
        return Err(ErrorCategory::Validation);
    }
    let context_size = request.messages.iter().fold(0_usize, |bytes, message| {
        bytes.saturating_add(message.text_size())
    });
    if context_size > MAX_CONTEXT_BYTES {
        return Err(ErrorCategory::ResourceExhausted);
    }
    // 使用内核统一消息类型。工件不接收供应商鉴权、工具目录或重试逻辑。
    let encoded = serde_json::to_vec(&ModelInput {
        messages: request.messages,
        remaining_tokens: request.remaining_tokens,
        remaining_cost_micros: request.remaining_cost_micros,
    })
    .map_err(|_| ErrorCategory::Internal)?;
    if encoded.len() > MAX_MODEL_INPUT_BYTES {
        return Err(ErrorCategory::ResourceExhausted);
    }
    Ok(encoded)
}

pub fn decode_reply(reply: MeasuredText) -> Result<ModelReply, ErrorCategory> {
    let usage = reply.usage;
    // 此版本不申请外部权限或费用。无效实测回执由内核保留待结算预算。
    if usage.estimated_cost != 0.0 || usage.cached_tokens > usage.input_tokens {
        return Err(ErrorCategory::Validation);
    }
    Ok(ModelReply {
        // 完整响应始终是终态文本。即使内容包含 JSON，也不解释成工具调用。
        action: ModelAction::Final(reply.text),
        usage: ModelUsage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cached_input_tokens: usage.cached_tokens,
            cost_micros: 0,
        },
    })
}

#[cfg(test)]
#[path = "../tests/unit/worker_model_wire.rs"]
mod tests;
