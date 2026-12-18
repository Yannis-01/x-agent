//! Agent Runtime 发布的领域事件的公开注册器。
//!
//! 运行时只发布领域事实；登记即声明发送范围（实例级），载荷原样落账；对外的
//! 事件名与字段整形在读侧 conversions 表完成（`sdk-integration` 的
//! `conversions/runtime.rs`）。状态迁移到空闲与运行失败是伴生事件
//! （`agent.idle` / `agent.failed`），一条状态/结算事件按对外契约产出两条帧。
//!
//! 助手回复的父消息来自本代次对会话消息事件的观察（信封外层 `reply_parent`
//! 标签），不依赖会话存储。

use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use context_management_contracts::session::service::MessageCreatedEvent;
use context_management_contracts::session::session::events::MessageCreatedPayload;
use context_management_contracts::session::{Message, MessageExt};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

/// 回复父消息的信封外层标签名；读侧翻译按同名取值（`conversions/runtime.rs`）。
pub(crate) const REPLY_PARENT_TAG: &str = "reply_parent";

/// 在插件激活时登记运行时事件的公开注册器；传输适配器缺席时由调用方跳过。
pub(crate) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    observe_reply_parents(context)?;
    registry.register(context, mappings())
}

/// 本代次观察到的每个会话最近一条用户或工具结果消息，作为助手回复的父消息。
static REPLY_PARENTS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn reply_parents() -> &'static Mutex<HashMap<String, String>> {
    REPLY_PARENTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 记录一条用户输入或工具结果作为后续助手回复的父消息。
pub(crate) fn note_reply_parent(session_id: &str, message_id: &str) {
    reply_parents()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(session_id.to_owned(), message_id.to_owned());
}

/// 助手回复的父消息：开始这一轮的用户输入或工具结果；没有观察时为 `None`。
pub(crate) fn parent_for_assistant(session_id: &str) -> Option<String> {
    reply_parents()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(session_id)
        .cloned()
}

/// 会话消息观察器：用户输入与工具结果记为后续助手回复的父消息。
fn observe_reply_parents(context: &PluginRunContext) -> std::io::Result<()> {
    context
        .on(
            Listener::<MessageCreatedEvent>::observer(
                move |_, envelope: EventEnvelope<MessageCreatedPayload>| async move {
                    // 工具结果是模型下一轮回复的输入：与用户消息一样作为助手回复的父消息。
                    if matches!(envelope.properties.message, Message::User(_) | Message::Tool(_)) {
                        note_reply_parent(
                            envelope.session_id().as_str(),
                            &envelope.properties.message.head().id.0,
                        );
                    }
                    Ok(())
                },
            )
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
        .map_err(std::io::Error::other)
}

/// 运行时公开事件的注册器映射；导出给测试与宿主在适配器上登记。
pub fn mappings() -> Vec<ErasedMapping> {
    vec![
        // 回复认定与收尾：`message.created` / 失败时的 `message.updated`（读侧整形，
        // 父消息随信封 `reply_parent` 标签带出）。
        EventMapping::<ev::LlmReplyStartedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ev::LlmReplyCompletedEvent>::envelope_typed(EventDelivery::Instance).into(),
        // 状态与结算：状态事件 + 空闲伴生、结算事件 + 失败伴生。
        EventMapping::<ev::AgentStatusChangedEvent>::envelope_typed(EventDelivery::Instance)
            .into(),
        EventMapping::<crate::AgentIdleEvent>::envelope_typed(
            EventDelivery::Instance,
        )
        .into(),
        EventMapping::<ev::AgentCompletedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<crate::AgentFailedEvent>::envelope_typed(
            EventDelivery::Instance,
        )
        .into(),
        // 排队区：入队后的全量快照与一次出队取走的条目。
        EventMapping::<crate::QueueSnapshotEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<crate::QueueConsumedEvent>::envelope_typed(EventDelivery::Instance).into(),
        // 实时流与工具进度：8 条信封事件（注册器形态）。
        EventMapping::<ev::LlmChunkReceivedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ev::LlmBlockReceivedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ev::ToolCallCompletedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ev::ToolCallProgressEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ev::ToolCallFileEditedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ev::ToolCallFileWatcherUpdatedEvent>::envelope_typed(
            EventDelivery::Instance,
        )
        .into(),
        EventMapping::<ev::LiveTokenEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ev::LiveToolPhaseEvent>::envelope_typed(EventDelivery::Instance).into(),
    ]
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
