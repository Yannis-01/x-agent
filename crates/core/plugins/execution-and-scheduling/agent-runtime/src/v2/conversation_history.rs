use core_contracts::SessionId;
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// 保存已完成的会话问答，供同一会话的后续 Run 读取。
#[derive(Clone, Default)]
pub(crate) struct ConversationHistory(Arc<Mutex<HashMap<SessionId, Vec<AdapterMessage>>>>);

impl ConversationHistory {
    pub(crate) fn messages(&self, session: &SessionId) -> Vec<AdapterMessage> {
        self.0
            .lock()
            .unwrap()
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn record(&self, session: &SessionId, prompt: String, reply: String) {
        self.0
            .lock()
            .unwrap()
            .entry(session.clone())
            .or_default()
            .extend([
                AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Text(prompt),
                },
                AdapterMessage {
                    role: Role::Assistant,
                    content: MessageContent::Text(reply),
                },
            ]);
    }
}
