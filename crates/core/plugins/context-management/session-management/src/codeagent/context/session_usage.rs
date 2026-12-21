//! 会话对象的累计 token 用量：由 context 在 `post/session/get` waterfall 上补齐。
//!
//! 用量是 context 领域的事实：每条助手消息带着它所属响应的 API usage。会话端点不读消息、也
//! 不做求和，它在返回前派发 `post/session/get`，由本组件把 `tokens` 写进响应体；同一会话的
//! 用量口径因此只有这一份。
//!
//! `reasoning` 与 `contextWindow` 没有数据来源，不输出。一条带 usage 的助手消息都没有时返回
//! `None`（用量未知），避免输出全零冒充真实值。

use context_management_contracts::session::service::SessionViewLog;
use context_management_contracts::session::{Message, SessionError};
use serde_json::Value;

/// 汇总会话消息里的 API usage。
///
/// `input` / `output` 与两条 cache 通道分别求和；`cache.read` 对应
/// `cache_read_input_tokens`，`cache.write` 对应 `cache_creation_input_tokens`。求和饱和，
/// 超出 `u64` 的脏数据不会回绕成小数。
pub fn sum_session_usage(messages: &[Message]) -> Option<Value> {
    let mut totals = UsageTotals::default();
    for message in messages {
        totals.add(message);
    }
    totals.value()
}

/// 通过会话视图日志只加载 assistant 槽位并累计用量，不物化整份消息列表；业务口径留在 context。
pub fn sum_session_usage_from_view(
    view: &dyn SessionViewLog,
) -> Result<Option<Value>, SessionError> {
    let mut totals = UsageTotals::default();
    view.for_each_slot(&mut |index, slot| {
        if !slot.is_assistant {
            return true;
        }
        match view.message(index) {
            Ok(Some(message)) => totals.add(&message),
            Ok(None) => {}
            Err(error) => {
                totals.error = Some(error);
                return false;
            }
        }
        true
    })?;
    if let Some(error) = totals.error.take() {
        return Err(error);
    }
    Ok(totals.value())
}

#[derive(Default)]
struct UsageTotals {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    seen: bool,
    error: Option<SessionError>,
}

impl UsageTotals {
    fn add(&mut self, message: &Message) {
        let Message::Assistant(body) = message else {
            return;
        };
        let Some(usage) = body.usage else {
            return;
        };
        self.seen = true;
        self.input = self.input.saturating_add(usage.input_tokens);
        self.output = self.output.saturating_add(usage.output_tokens);
        self.cache_read = self
            .cache_read
            .saturating_add(usage.cache_read_input_tokens);
        self.cache_write = self
            .cache_write
            .saturating_add(usage.cache_creation_input_tokens);
    }

    fn value(&self) -> Option<Value> {
        self.seen.then(|| {
            serde_json::json!({
                "input": self.input,
                "output": self.output,
                "cache": { "read": self.cache_read, "write": self.cache_write },
            })
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context/session_usage/tests.rs"]
mod tests;
