use crate::session::session_revert::events::{MessageRemovedPayload, SessionRevertedPayload};
use cordis_rs::Event;

/// 会话回退完成后发布的 Cordis 事件 `session/reverted`，通过 `emit` 分发。
pub struct SessionRevertedEvent;

impl Event for SessionRevertedEvent {
    const NAME: &'static str = "session/reverted";
    type Args = SessionRevertedPayload;
    type Output = ();
}

/// 消息被删除或回退移除后逐条发布的 Cordis 事件 `message/removed`，通过 `emit` 分发。
pub struct MessageRemovedEvent;

impl Event for MessageRemovedEvent {
    const NAME: &'static str = "message/removed";
    type Args = MessageRemovedPayload;
    type Output = ();
}
