//! 会话回退相关的事件业务属性：`session-management/session/reverted` 由 session-revert 服务发布，
//! `session-management/message/removed` 由 session-revert 服务和会话插件（删除、回退消息）发布。
//! 两者都以 `EventEnvelope` 包裹，会话归属在外层，这里的属性不再带 `session_id`。

use crate::CheckpointId;
use crate::session::{Message, MessageId};
use serde::{Deserialize, Serialize};
use serde_json::Map;
use serde_json::Value;

/// `session-management/session/reverted` 的业务属性，会话回退完成后通过 `emit` 发出。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRevertedPayload {
    pub message_id: MessageId,
    pub part_id: Option<CheckpointId>,
    pub snapshot: Option<Map<String, Value>>,
}

/// `session-management/message/removed` 的业务属性：一条消息离开会话视图后通过 `emit` 发出，每条消息一个事件。
///
/// 回退重建视图后由 session-revert 服务发出；删除或回退消息成功后由会话插件发出。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageRemovedPayload {
    pub message_id: MessageId,
    pub info: Option<RemovedMessageInfo>,
}

/// 被移除的消息离开视图时的内容。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemovedMessageInfo {
    pub uuid: String,
    /// 离开视图时的消息内容。
    pub message: Message,
}
