//! `message/created` 的伴生事件：一条消息事件按对外 wire 契约投影成多条帧时，
//! 每条帧一条伴生事件，与主事件同一发射点、同一信封来源。
//!
//! - [`MessageTextPartEvent`] → `message.part.updated`（用户正文的可持久化片段）
//! - [`MessageBodyUpdatedEvent`] → `message.updated`（会话写入的整条消息刷新）

use crate::session::message_notification::events::MessageTextPart;
use crate::session::MessageCreatedPayload;
use cordis_rs::Event;
use core_domain_events::EventEnvelope;

/// `session-management/message/text-part`，用户消息持久化成功后逐文本块通过 `emit` 分发；
/// 业务属性放在 `EventEnvelope` 里，会话归属在外层。
pub struct MessageTextPartEvent;

impl Event for MessageTextPartEvent {
    const NAME: &'static str = "session-management/message/text-part";
    type Args = EventEnvelope<MessageTextPart>;
    type Output = ();
}

/// `session-management/message/body-updated`，一条消息进入会话视图后通过 `emit` 分发；
/// 业务属性放在 `EventEnvelope` 里，会话归属在外层，父消息事实在外层标签
/// （`message_facts_tags::PARENT_MESSAGE_ID`）。
///
/// 载荷与 `message/created` 主事件同一结构（同一消息、同一读取形状）。
pub struct MessageBodyUpdatedEvent;

impl Event for MessageBodyUpdatedEvent {
    const NAME: &'static str = "session-management/message/body-updated";
    type Args = EventEnvelope<MessageCreatedPayload>;
    type Output = ();
}
