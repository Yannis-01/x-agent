//! 续推的追加输入：扩展要求继续时附带的文字，作为一条用户消息交给下一轮的模型请求。
//!
//! 有会话服务时写入会话，下一轮装配请求时从会话读到；没有会话服务时只留在本次运行内。

use super::session_append_invoke::{append_message, conversation_message, session_service};
use super::{LoopContext, LoopEngine};
use agent_runtime_contracts::execution_and_scheduling::Continuation;
use context_management_contracts::session::{Message, MessageBlock, MessageRole};
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use serde_json::Value;

/// `meta` 里标记追加输入来源的键；值为提出续推的来源。
const CONTINUATION_SOURCE_KEY: &str = "agentContinuation";

/// 返回扩展是否附带了追加输入：没有设置，或者只有空白时为假。
pub(super) fn has_continuation_input(input: Option<&str>) -> bool {
    input.is_some_and(|text| !text.trim().is_empty())
}

/// 构造追加输入对应的消息：一条合成的、静音的用户消息，正文只有追加输入的文字。
///
/// 静音表示会话服务不发布这条消息的事件，客户端不会实时收到它；消息照常落盘，
/// 下一轮装配请求时模型仍能读到。`source` 不为空时写入 `meta` 的 `agentContinuation`，
/// 标明它由哪个来源的续推产生。
pub(super) fn continuation_message(text: &str, source: &str) -> Message {
    let mut message =
        conversation_message(MessageRole::User, vec![MessageBlock::Text(text.to_owned())]);
    message.synthesized = true;
    message.is_mute = true;
    if !source.is_empty() {
        message.meta.insert(
            CONTINUATION_SOURCE_KEY.to_owned(),
            Value::String(source.to_owned()),
        );
    }
    message
}

/// 追加输入在本次运行内对应的模型消息：一条只含追加输入文字的用户消息。
fn continuation_input_in_run(text: &str) -> AdapterMessage {
    AdapterMessage {
        role: Role::User,
        content: MessageContent::Text(text.to_owned()),
    }
}

impl LoopEngine {
    /// 把扩展附带的追加输入交给下一轮的模型请求；没有附带输入，或者追加输入只有空白时什么也不做。
    ///
    /// 有会话服务时写成一条用户消息，写入失败时返回错误说明。没有会话服务时
    /// （没有宿主上下文，或者宿主没有提供会话服务）作为一条用户消息追加到本次运行的消息历史，
    /// 之后的轮次继续带着它。
    ///
    /// 返回的错误说明只来自会话服务，不包含追加输入的正文。
    pub(super) async fn append_continuation_input(
        &self,
        ctx: &mut LoopContext,
        decision: &Continuation,
    ) -> Result<(), String> {
        // 没有附带输入，或者追加输入只有空白时，视为没有附带输入。
        let Some(input) = decision.input.as_deref() else {
            return Ok(());
        };
        if !has_continuation_input(Some(input)) {
            return Ok(());
        }
        let sessions = match self.plugin_ctx.as_ref().map(session_service) {
            Some(Ok(sessions)) => sessions,
            // 这里只取错误说明：这一类错误统一由调用方记为续推阶段的错误，不沿用原来的错误原因。
            Some(Err((_, error))) => return Err(error),
            None => None,
        };
        let Some(sessions) = sessions else {
            ctx.model_history.push(continuation_input_in_run(input));
            return Ok(());
        };
        append_message(
            &sessions,
            &ctx.input.session_id,
            continuation_message(input, &decision.source),
        )
        .await
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/continuation_input.rs"]
mod tests;
