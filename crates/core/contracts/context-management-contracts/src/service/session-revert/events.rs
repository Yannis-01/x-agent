use crate::session::session_revert::events::{MessageRemovedPayload, SessionRevertedPayload};
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/session/reverted`，会话回退完成后通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct SessionRevertedEvent;

impl Event for SessionRevertedEvent {
    const NAME: &'static str = "session-management/session/reverted";
    type Args = EventEnvelope<SessionRevertedPayload>;
    type Output = ();
}

/// `session-management/message/removed`，消息被删除或回退移除后逐条通过 `emit` 分发；业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct MessageRemovedEvent;

impl Event for MessageRemovedEvent {
    const NAME: &'static str = "session-management/message/removed";
    type Args = EventEnvelope<MessageRemovedPayload>;
    type Output = ();
}
