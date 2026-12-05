//! 会话回退相关的事件载荷：`session/reverted` 由 session-revert 服务发布，`message/removed`
//! 由 session-revert 服务和会话插件（删除、回退消息）发布。

use crate::session::{Message, MessageId};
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

/// `message/removed`：一条消息离开会话视图后通过 `emit` 发出，每条消息一个事件。
///
/// 回退重建视图后由 session-revert 服务发出；删除或回退消息成功后由会话插件发出。
#[derive(Clone, Debug)]
pub struct MessageRemovedPayload {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub info: Option<RemovedMessageInfo>,
}

/// 被移除的消息离开视图时的内容。
#[derive(Clone, Debug)]
pub struct RemovedMessageInfo {
    pub uuid: String,
    /// 离开视图时的消息内容。
    pub message: Message,
}
