//! 会话对象的累计 token 用量：由 context 在 `post/session/get` waterfall 上补齐。
//!
//! 用量是 context 领域的事实：每条助手消息带着它所属响应的 API usage。会话端点不读消息、也
//! 不做求和，它在返回前派发 `post/session/get`，由本组件把 `tokens` 写进响应体；同一会话的
//! 用量口径因此只有这一份。
//!
//! `reasoning` 与 `contextWindow` 没有数据来源，不输出。一条带 usage 的助手消息都没有时返回
//! `None`（用量未知），避免输出全零冒充真实值。

use context_management_contracts::session::Message;
use serde_json::Value;

/// 汇总会话消息里的 API usage。
///
/// `input` / `output` 与两条 cache 通道分别求和；`cache.read` 对应
/// `cache_read_input_tokens`，`cache.write` 对应 `cache_creation_input_tokens`。求和饱和，
/// 超出 `u64` 的脏数据不会回绕成小数。
pub fn sum_session_usage(messages: &[Message]) -> Option<Value> {
    let mut input = 0_u64;
    let mut output = 0_u64;
    let mut cache_read = 0_u64;
    let mut cache_write = 0_u64;
    let mut seen = false;
    for message in messages {
        let Message::Assistant(body) = message else {
            continue;
        };
        let Some(usage) = body.usage else {
            continue;
        };
        seen = true;
        input = input.saturating_add(usage.input_tokens);
        output = output.saturating_add(usage.output_tokens);
        cache_read = cache_read.saturating_add(usage.cache_read_input_tokens);
        cache_write = cache_write.saturating_add(usage.cache_creation_input_tokens);
    }
    seen.then(|| {
        serde_json::json!({
            "input": input,
            "output": output,
            "cache": { "read": cache_read, "write": cache_write },
        })
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context/session_usage/tests.rs"]
mod tests;
