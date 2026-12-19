//! 会话管理插件发布的会话与上下文事件的公开投影。
//!
//! 事件都由本插件发出（会话生命周期与消息事件来自本组件，元数据、压缩、文件历史与用量
//! 事件来自同一 crate 内的其它组件）。全部按注册器形态登记——登记即声明发送范围（实例
//! 级），路由由信封外层推导，载荷原样落账；对外的字段整形与事件名翻译全部在读侧的
//! conversions 表完成（`sdk-integration/…/conversions/session_management.rs`）。
//!
//! - 发射侧（`CordisEventSink` 等）把信封可见性设为对外，并把状态依赖的事实（会话目录、
//!   创建时刻、标题、助手消息的父消息）在构造信封前取好写进外层标签（`session_facts`）。
//! - `message/created` 的对外 wire 契约是三条帧（`message.created` + 用户正文的
//!   `message.part.updated` + `message.updated`）：主事件之外发射两个伴生事件
//!   （`message-notification` 契约），每条帧各一条记录，与旧闭包投影的帧数一致。
//! - `session-meta` 的标题更新经这里的观察器喂进会话显示事实登记表，供关闭/删除通知
//!   补齐 `info.title`。
//! - `session/state-restored` 不产生对外通知（恢复已有会话不是新建），不登记映射，
//!   事实登记在发射侧完成。

use context_management_contracts::context::context_usage::ContextUsageEvent;
use context_management_contracts::session::service::file_backup::events::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::message_notification::{
    MessageBodyUpdatedEvent, MessageTextPartEvent,
};
use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
use context_management_contracts::session::service::session_revert::events::MessageRemovedEvent;
use context_management_contracts::session::service::session_revert::events::SessionRevertedEvent;
use context_management_contracts::session::service::{
    MessageCreatedEvent, SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent,
    SessionStateRestoredEvent,
};
use context_management_contracts::session_management::service::compact::{
    CompactBoundaryEvent, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
    SessionCompactedEvent,
};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, PublicEventMappingService,
};
use std::sync::Arc;

use super::session_facts::SessionFactsCache;

/// 在插件激活时登记本插件的会话与上下文投影；传输适配器缺席时由调用方跳过。
///
/// `facts` 是发射侧构造信封时用的会话显示事实登记表；标题观察器与它共享同一份。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
    facts: Arc<SessionFactsCache>,
) -> std::io::Result<()> {
    super::session_facts::observe_meta_title(context, Arc::clone(&facts))?;
    registry.register(context, mappings())
}

fn mappings() -> Vec<ErasedMapping> {
    // 已迁统一入口的注册器登记：会话生命周期、消息通知（含伴生）、回退、文件历史、
    // 元数据增量、上下文用量、压缩边界、压缩开始/增量/终态、压缩提交。登记即声明发送
    // 范围（实例级）；载荷原样落账，对外整形在读侧。
    vec![
        EventMapping::<SessionCreatedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<SessionClosedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<SessionDeletedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<MessageCreatedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<MessageTextPartEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<MessageBodyUpdatedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<MessageRemovedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<SessionCompactedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<SessionRevertedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<FileHistoryUpdatedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<SessionMetaUpdatedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<ContextUsageEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<CompactBoundaryEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<CompactionEndedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<CompactionStartedEvent>::envelope_typed(EventDelivery::Instance).into(),
        EventMapping::<CompactionDeltaEvent>::envelope_typed(EventDelivery::Instance).into(),
    ]
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/codeagent/session/public_events/tests.rs"]
mod tests;
