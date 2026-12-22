//! 用户批准操作时附带的反馈：写进会话，让模型在后续轮次看到。
//!
//! 反馈不是用户输入的提示，是一条合成的用户消息，meta 标明来源，客户端和导出
//! 据此与真实输入区分。会话服务缺席或写入失败时保持缺失，不影响已接受的批准。

use context_management_contracts::SessionId;
use context_management_contracts::session::MessageBlock;
use context_management_contracts::session::service::session::SessionService;
use context_management_contracts::session::{ConversationMessage, ConversationMessageExt, Message};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, ServiceVisibility};
use serde_json::Value;

const INPUT_ORIGIN_META_KEY: &str = "inputOrigin";
const INPUT_ORIGIN_SYSTEM: &str = "system";
const INPUT_PLUGIN_META_KEY: &str = "inputPlugin";
const INPUT_KIND_META_KEY: &str = "inputKind";
const PLUGIN_NAME: &str = "permission-approval";
const INPUT_KIND: &str = "approval-feedback";

/// 把批准时附带的反馈写入会话；没有反馈或会话不可写时不做任何事。
pub(super) async fn record_approval_feedback(
    context: &Context,
    session_id: &str,
    tool_name: &str,
    feedback: &str,
) {
    let feedback = feedback.trim();
    if feedback.is_empty() {
        return;
    }
    let Some(service) = context
        .reflect()
        .get::<SessionService>(ServiceVisibility::Published)
        .ok()
        .flatten()
    else {
        return;
    };
    let text = format!(
        "[Approval feedback] The user approved {tool_name} and added: {feedback}"
    );
    let mut body = ConversationMessage::new(vec![MessageBlock::Text { text }]);
    body.synthesized = true;
    body.head.meta.insert(
        INPUT_ORIGIN_META_KEY.to_owned(),
        Value::String(INPUT_ORIGIN_SYSTEM.to_owned()),
    );
    body.head.meta.insert(
        INPUT_PLUGIN_META_KEY.to_owned(),
        Value::String(PLUGIN_NAME.to_owned()),
    );
    body.head
        .meta
        .insert(INPUT_KIND_META_KEY.to_owned(), Value::String(INPUT_KIND.to_owned()));
    let message = Message::User(body);
    let session_id = SessionId::from(session_id);
    let appended = service
        .api
        .append_message(&session_id, message, None)
        .await;
    if appended.is_err() {
        agent_telemetry::event!(Warn, "approval feedback could not be recorded");
        tracing::warn!(
            target: crate::LOG_TARGET,
            error_kind = "approval_feedback_append_failed",
            "approval feedback could not be recorded"
        );
    }
}
