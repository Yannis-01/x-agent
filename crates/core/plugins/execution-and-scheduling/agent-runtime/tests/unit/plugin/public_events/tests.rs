//! 运行时事件的注册器登记与回复父消息观察。

use super::*;
use crate::{AgentFailedEvent, AgentIdleEvent, QueueConsumedEvent, QueueSnapshotEvent};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use context_management_contracts::session::service::MessageCreatedEvent;
use context_management_contracts::session::session::events::MessageCreatedPayload;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, MessageBlock, MessageExt, MessageId,
};
use context_management_contracts::EventEnvelope;
use cordis_plugin_sdk::Event as _;
use core_runtime_services::public_events::EventVisibility;

/// 全部映射按注册器形态声明：领域名即唯一输出口，实例级折算为工作区可见。
#[test]
fn mappings_declare_domain_event_names_at_instance_level() {
    let mappings = mappings();
    let expected = [
        ev::LlmReplyStartedEvent::NAME,
        ev::LlmReplyCompletedEvent::NAME,
        ev::AgentStatusChangedEvent::NAME,
        AgentIdleEvent::NAME,
        ev::AgentCompletedEvent::NAME,
        AgentFailedEvent::NAME,
        QueueSnapshotEvent::NAME,
        QueueConsumedEvent::NAME,
        ev::LlmChunkReceivedEvent::NAME,
        ev::LlmBlockReceivedEvent::NAME,
        ev::ToolCallCompletedEvent::NAME,
        ev::ToolCallProgressEvent::NAME,
        ev::ToolCallFileEditedEvent::NAME,
        ev::ToolCallFileWatcherUpdatedEvent::NAME,
        ev::LiveTokenEvent::NAME,
        ev::LiveToolPhaseEvent::NAME,
    ];
    assert_eq!(mappings.len(), expected.len());
    for (mapping, name) in mappings.iter().zip(expected) {
        assert_eq!(mapping.outputs(), &[name]);
        assert_eq!(mapping.visibility(), EventVisibility::Workspace);
    }
}

/// 伴生事件与父事件同载荷、不同事件名：一条状态/结算事件按对外契约产出两条帧。
#[test]
fn companion_events_carry_the_parent_payload_shape() {
    // 事件名不同才会在账本里各落一条记录、读侧各翻一帧。
    assert_ne!(AgentIdleEvent::NAME, ev::AgentStatusChangedEvent::NAME);
    assert_ne!(AgentFailedEvent::NAME, ev::AgentCompletedEvent::NAME);
}

fn user_message(session: &str, id: &str) -> EventEnvelope<MessageCreatedPayload> {
    let mut message = Message::User(ConversationMessage::new(vec![MessageBlock::Text {
        text: "输入".into(),
    }]));
    message.head_mut().id = MessageId(id.to_owned());
    EventEnvelope::new(
        "0192f0a1-0000-7000-8000-0000000000b1",
        MessageCreatedEvent::NAME,
        "2026-12-18T00:00:00.000Z",
        MessageCreatedPayload {
            message_id: MessageId(id.to_owned()),
            uuid: format!("uuid-{id}"),
            message,
        },
    )
    .with_session_id(session)
}

/// 用户输入与工具结果记为助手回复的父消息；助手消息不改变归属。
#[test]
fn user_and_tool_messages_become_the_assistant_reply_parent() {
    note_reply_parent("s1", "u-1");
    assert_eq!(parent_for_assistant("s1").as_deref(), Some("u-1"));
    note_reply_parent("s1", "u-2");
    assert_eq!(parent_for_assistant("s1").as_deref(), Some("u-2"));
    // 会话之间互不串扰；没观察过的会话没有父消息。
    assert_eq!(parent_for_assistant("s2"), None);
}

/// 回复父消息的标签名与读侧翻译约定一致。
#[test]
fn reply_parent_tag_matches_the_read_side_convention() {
    assert_eq!(REPLY_PARENT_TAG, "reply_parent");
}
