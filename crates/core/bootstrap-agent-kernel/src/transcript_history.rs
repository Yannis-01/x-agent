//! Builds model context from a durable conversation prefix and current Run facts.

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{
    AssembleRequest, AssembledContext, ContextAssembler, ContextMessage,
};
use codeagent_plugin_agent_kernel::{DefaultContextAssembler, SqliteRunStore};
use context_management_contracts::session::{
    Message, MessageBlock, MessageExt, service::SessionService,
};
use context_management_contracts::transcript::ConfirmedRead;
use core_contracts::SessionId;
use core_contracts::agent_kernel::{KernelError, KernelErrorCode, ModelBlock};
use futures_util::future::BoxFuture;

pub(super) struct TranscriptHistory {
    store: Arc<SqliteRunStore>,
    sessions: Arc<SessionService>,
    assembly: DefaultContextAssembler,
}

impl TranscriptHistory {
    pub(super) fn new(store: Arc<SqliteRunStore>, sessions: Arc<SessionService>) -> Self {
        let assembly = DefaultContextAssembler::new(store.clone());
        Self {
            store,
            sessions,
            assembly,
        }
    }
}

fn history_unavailable() -> KernelError {
    KernelError::new(
        KernelErrorCode::NotReady,
        "confirmed conversation history is unavailable",
    )
}

impl ContextAssembler for TranscriptHistory {
    fn assemble<'a>(
        &'a self,
        request: AssembleRequest,
    ) -> BoxFuture<'a, Result<AssembledContext, KernelError>> {
        Box::pin(async move {
            let input = self
                .store
                .transcript_export_input(&request.turn_id, &request.run_id)?
                .ok_or_else(history_unavailable)?;
            let session_id = SessionId::new(input.conversation_id.as_str());
            let historical = self
                .sessions
                .api
                .confirmed_messages(
                    &session_id,
                    ConfirmedRead {
                        revision: input.revision.0,
                        operation_id: input.operation_id.as_str().to_owned(),
                    },
                )
                .await
                .map_err(|_| history_unavailable())?;
            let Some(Message::User(last)) = historical.last() else {
                return Err(history_unavailable());
            };
            if last.head.id.0 != input.input_id.as_str()
                || !matches!(last.content.as_slice(), [MessageBlock::Text { text }] if text == &request.input)
            {
                return Err(history_unavailable());
            }

            let mut messages = Vec::new();
            let mut leading = true;
            for message in historical {
                let Some(message) = project(message, leading)? else {
                    continue;
                };
                leading &= message.role == "system";
                messages.push(message);
            }
            self.assembly
                .assemble_with_confirmed_prefix(request, messages)
                .await
        })
    }
}

fn project(message: Message, leading: bool) -> Result<Option<ContextMessage>, KernelError> {
    let role = match &message {
        Message::System(_) if leading => "system",
        // The current model adapter accepts system blocks only at the head.
        Message::System(_) | Message::User(_) => "user",
        Message::Assistant(_) => "assistant",
        Message::Tool(_) => "tool",
        // Attachments are injected by the context service at pre-context, the
        // same as the legacy runtime; they are not part of the durable history.
        Message::Attachment(_)
        | Message::Extension(_)
        | Message::CompactBoundary(_)
        | Message::RevertBoundary(_) => return Ok(None),
    };
    let mut content = Vec::new();
    for block in message.blocks() {
        let block = match block {
            MessageBlock::Text { text } => ModelBlock::Text(text.clone()),
            MessageBlock::Thinking { thinking } => ModelBlock::Reasoning(thinking.clone()),
            MessageBlock::Image { value } => host_block(
                "image",
                serde_json::json!({
                    "type": "image",
                    "source": value,
                }),
            ),
            MessageBlock::Document { value } => host_block(
                "document",
                serde_json::json!({
                    "type": "extension",
                    "block_type": "document",
                    "payload": value,
                }),
            ),
            MessageBlock::ToolUse { id, name, input } => host_block(
                "tool_use",
                serde_json::json!({
                    "type": "tool_use",
                    "id": id.as_str(),
                    "name": name,
                    "input": input,
                }),
            ),
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => host_block(
                "tool_result",
                serde_json::json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id.as_str(),
                    "content": content,
                    "is_error": is_error,
                }),
            ),
        };
        content.push(block);
    }
    Ok((!content.is_empty()).then_some(ContextMessage {
        role: role.to_owned(),
        content,
    }))
}

/// 宿主内容块：`payload` 是 provider 内容块的 JSON 形态，由 ModelPort 还原。
fn host_block(kind: &str, payload: serde_json::Value) -> ModelBlock {
    ModelBlock::Content(core_contracts::agent_kernel::ModelContent::new(
        kind, payload,
    ))
}
