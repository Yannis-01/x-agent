//! Hook `additionalContext` -> context-management attachment bridge.
//!
//! Hook bridges only record raw text for a session. The next model request drains
//! the queue through `post/context`, converts it to a typed attachment, and
//! persists that attachment for later requests while attaching it to this one.

use context_management_contracts::DecisionAction;
use context_management_contracts::context::context_attachments::AttachmentSerializeService;
use context_management_contracts::context::service::ContextAttachmentsService;
use context_management_contracts::context::service::ContextPostContextEvent;
use context_management_contracts::context::{PostContextDecision, PostContextPayload};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    AttachmentMessage, AttachmentMessageExt, Message, SessionError,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

pub(crate) const HOOK_ADDITIONAL_CONTEXT: &str = "hook_additional_context";
const MAX_SESSIONS: usize = 4096;
const MAX_ITEMS_PER_SESSION: usize = 1024;

#[derive(Clone, Debug)]
pub(crate) struct HookContextItem {
    pub(crate) hook_name: String,
    pub(crate) hook_event: String,
    pub(crate) texts: Vec<String>,
}

#[derive(Default)]
pub(crate) struct HookContextQueue(Mutex<HashMap<String, Vec<HookContextItem>>>);

impl HookContextQueue {
    pub(crate) fn record(&self, session: &str, hook_name: &str, texts: &[String]) {
        if texts.is_empty() || session.is_empty() || hook_name.is_empty() {
            return;
        }
        let mut sessions = self.0.lock().unwrap();
        if !sessions.contains_key(session) && sessions.len() >= MAX_SESSIONS {
            agent_telemetry::event!(Warn, "hook.context_queue_overload");
            tracing::warn!("hook.context_queue_overload");
            return;
        }
        let items = sessions.entry(session.to_owned()).or_default();
        if items.len() >= MAX_ITEMS_PER_SESSION {
            agent_telemetry::event!(Warn, "hook.context_queue_overload");
            tracing::warn!("hook.context_queue_overload");
            return;
        }
        items.push(HookContextItem {
            hook_name: hook_name.to_owned(),
            hook_event: hook_name.to_owned(),
            texts: texts.to_vec(),
        });
    }

    pub(crate) fn clear(&self, session: &str) {
        self.0.lock().unwrap().remove(session);
    }

    pub(crate) fn clear_all(&self) {
        self.0.lock().unwrap().clear();
    }

    fn take_attachments(&self, session: &str) -> Vec<AttachmentMessage> {
        let items = self.0.lock().unwrap().remove(session).unwrap_or_default();
        items
            .into_iter()
            .filter_map(|item| item.into_attachment())
            .collect()
    }
}

impl HookContextItem {
    fn into_attachment(self) -> Option<AttachmentMessage> {
        if self.texts.is_empty() {
            return None;
        }
        let value = json!({
            "content": self.texts,
            "hookName": self.hook_name,
            "hookEvent": self.hook_event,
        });
        Some(AttachmentMessage::new(HOOK_ADDITIONAL_CONTEXT, value).with_is_mute(true))
    }
}

pub(crate) fn register(ctx: &PluginRunContext, queue: Arc<HookContextQueue>) -> io::Result<()> {
    let listener_queue = queue.clone();
    let listener_sessions = ctx
        .get::<SessionService>()
        .ok()
        .map(|sessions| sessions.clone());
    ctx.on(Listener::<ContextPostContextEvent>::around(
        move |_, payload: PostContextPayload, next| {
            let queue = listener_queue.clone();
            let sessions = listener_sessions.clone();
            Box::pin(async move {
                let session_id = payload.session_id.clone();
                let mut decision: PostContextDecision = next.run(payload).await?;
                if decision.action == DecisionAction::Final {
                    let attachments = queue.take_attachments(session_id.as_str());
                    if !attachments.is_empty()
                        && let Some(sessions) = sessions.as_ref()
                    {
                        persist_attachments(sessions, &session_id, &attachments).await;
                    }
                    decision.additional_attachments.extend(attachments);
                }
                Ok(decision)
            })
        },
    )
    .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;

    if let Ok(attachments) = ctx.get::<ContextAttachmentsService>() {
        let outcome = attachments.call(|service, _| {
            service.api.register_attachment_serialize_service(
                HOOK_ADDITIONAL_CONTEXT,
                Box::new(HookAdditionalContextSerializer),
            )
        });
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(SessionError::InvalidInput(_))) => {
                agent_telemetry::event!(Debug, "hook.attachment_serializer_already_registered");
                tracing::debug!("hook.attachment_serializer_already_registered");
            }
            _ => {
                agent_telemetry::event!(Warn, "hook.attachment_serializer_registration_failed");
                tracing::warn!("hook.attachment_serializer_registration_failed")
            }
        }
    }
    Ok(())
}

async fn persist_attachments(
    sessions: &cordis_plugin_sdk::ServiceRef<SessionService>,
    session_id: &context_management_contracts::SessionId,
    attachments: &[AttachmentMessage],
) {
    for attachment in attachments {
        let session_id = session_id.clone();
        let message = Message::Attachment(attachment.clone());
        let outcome = sessions
            .call_async(move |sessions, _| async move {
                sessions
                    .api
                    .append_message(&session_id, message, None)
                    .await
            })
            .await;
        if !matches!(outcome, Ok(Ok(_))) {
            agent_telemetry::event!(Warn, "hook.context_attachment_persist_failed");
            tracing::warn!("hook.context_attachment_persist_failed");
        }
    }
}

/// Old CodeAgent rendered one hook attachment as a muted user message wrapped in
/// `system-reminder`; keep the same model-facing text and UI invisibility.
struct HookAdditionalContextSerializer;

impl AttachmentSerializeService for HookAdditionalContextSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        if attachment.subtype != HOOK_ADDITIONAL_CONTEXT {
            return Err(SessionError::InvalidInput(
                "unexpected hook context attachment subtype".into(),
            ));
        }
        let Value::Object(fields) = &attachment.content else {
            return Err(SessionError::InvalidInput(
                "hook context attachment content must be an object".into(),
            ));
        };
        let hook_name = fields
            .get("hookName")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                SessionError::InvalidInput("hook context attachment has no hookName".into())
            })?;
        let texts = fields
            .get("content")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if texts.is_empty() {
            return Err(SessionError::InvalidInput(
                "hook context attachment has no text".into(),
            ));
        }
        let text = format!(
            "<system-reminder>\n{} hook additional context: {}\n</system-reminder>",
            hook_name,
            texts.join("\n"),
        );
        Ok(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text),
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/hook_context.rs"]
mod tests;
