//! 把运行中产生的对话写回会话：轮次循环开始前写入用户输入，模型回复里每个内容块完成时各写入一条消息。

use super::{LoopContext, LoopEngine};
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopErrorReason};
use context_management_contracts::{
    SessionId,
    pending_deps::ToolUseId,
    session::{
        Message, MessageBlock, MessageId, MessageKind, MessageRole, service::SessionService,
    },
};
use cordis_plugin_sdk::{PluginRunContext, ServiceLookupError, ServiceRef};
use model_access_contracts::inference::ContentBlock;

impl LoopEngine {
    /// 在轮次循环开始前把本次运行的用户输入写入会话。
    ///
    /// 会话服务未发布或未声明时跳过；写入失败记为循环开始阶段的错误，并结束本次运行。
    pub(super) async fn append_user_input(&self, ctx: &mut LoopContext) {
        let sessions = match self.plugin_ctx.as_ref().map(session_service) {
            Some(Ok(sessions)) => sessions,
            Some(Err((reason, error))) => {
                ctx.record_error(ErrorPhase::LoopStart, reason, error);
                ctx.stop.lock().unwrap().fail();
                return;
            }
            None => return,
        };
        let Some(sessions) = sessions else {
            return;
        };
        let session_id = ctx.input.session_id.clone();
        let message = user_message(ctx.input.prompt.text.as_str());
        if let Err(error) = append_message(&sessions, &session_id, message).await {
            ctx.record_error(ErrorPhase::LoopStart, LoopErrorReason::HandlerFailed, error);
            ctx.stop.lock().unwrap().fail();
        } else {
            ctx.user_input_persisted = true;
        }
    }
}

/// 取会话写入服务。服务未发布或未声明时视为不需要写入，返回 `None`。
pub(super) fn session_service(
    plugin_ctx: &PluginRunContext,
) -> Result<Option<ServiceRef<SessionService>>, (LoopErrorReason, String)> {
    match plugin_ctx.get::<SessionService>() {
        Ok(service) => Ok(Some(service)),
        Err(ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. }) => Ok(None),
        Err(error) => Err((LoopErrorReason::HandlerFailed, error.to_string())),
    }
}

/// 向会话追加一条消息，不校验修订；失败时返回错误描述。
pub(super) async fn append_message(
    sessions: &ServiceRef<SessionService>,
    session_id: &SessionId,
    message: Message,
) -> Result<(), String> {
    sessions
        .call_async(|sessions, _| async move {
            sessions.api.append_message(session_id, message, None).await
        })
        .await
        .map_err(|error| error.to_string())?
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

/// 模型回复里一个已完成的内容块对应的助手消息，一个内容块一条消息。
/// 只有思考、正文和工具调用会写入会话，其他内容块返回 `None`。
pub(super) fn block_message(block: &ContentBlock) -> Option<Message> {
    let block = match block {
        ContentBlock::Text { text, .. } => MessageBlock::Text(text.clone()),
        ContentBlock::Thinking { thinking, .. } => MessageBlock::Thinking(thinking.clone()),
        ContentBlock::ToolUse {
            id, name, input, ..
        } => MessageBlock::ToolUse {
            id: ToolUseId(id.clone()),
            name: name.clone(),
            input: input.clone(),
        },
        _ => return None,
    };
    Some(conversation_message(MessageRole::Assistant, vec![block]))
}

/// 把模型回复里一个已完成的内容块写入会话。
/// 没有会话服务，或该内容块不需要写入时，什么也不做。
pub(super) async fn append_completed_block(
    sessions: Option<&ServiceRef<SessionService>>,
    session_id: &SessionId,
    block: &ContentBlock,
    model_message_id: Option<&str>,
) -> Result<(), String> {
    let (Some(sessions), Some(mut message)) = (sessions, block_message(block)) else {
        return Ok(());
    };
    message.model_response_id = model_message_id.map(str::to_owned);
    append_message(sessions, session_id, message).await
}

/// 一条对话消息。ID、UUID 和时间戳留空，由会话服务在写入时补全。
fn conversation_message(role: MessageRole, content: Vec<MessageBlock>) -> Message {
    Message {
        id: MessageId(String::new()),
        uuid: String::new(),
        role,
        kind: MessageKind::Conversation,
        content,
        timestamp: String::new(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    }
}

/// 用户输入对应的用户消息，只包含输入正文。
fn user_message(text: &str) -> Message {
    conversation_message(MessageRole::User, vec![MessageBlock::Text(text.to_owned())])
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/session_messages.rs"]
mod session_messages;
