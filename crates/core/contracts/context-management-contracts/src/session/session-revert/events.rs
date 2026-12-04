//! session-revert 发布的事件载荷。

use crate::session::MessageId;
use crate::{CheckpointId, SessionId};
use serde_json::Map;
use serde_json::Value;

/// `session/reverted` 在会话回退完成后通过 `emit` 发出。
#[derive(Clone, Debug)]
pub struct SessionRevertedPayload {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub part_id: Option<CheckpointId>,
    pub snapshot: Option<Map<String, Value>>,
}

/// `message/removed` 在回退重建视图后逐条通过 `emit` 发出。
#[derive(Clone, Debug)]
pub struct MessageRemovedPayload {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub info: Option<RemovedMessageInfo>,
}

#[derive(Clone, Debug)]
pub struct RemovedMessageInfo {
    pub uuid: String,
}
