//! 将公开事件和控制帧转换为 SDK 的 SSE 输出格式。
mod data;
mod hook_management;
mod language_service;
mod mcp;
mod message;
mod model;
mod permission;
mod runtime;
mod server;
mod session_management;
mod task_jobs;
mod team;

use super::adapted::AdaptedEvent;
use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::{
    SseOutputError, SseOutputFrame, SseWireFrame,
};
use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

/// 按事件类型登记的转换函数：返回 `None` 表示这条记录保持原样输出。
type EventAdapter = fn(&PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError>;

static EVENT_ADAPTERS: LazyLock<HashMap<&str, EventAdapter>> = LazyLock::new(|| {
    let mut adapters = HashMap::new();
    for group in [
        message::ADAPTERS,
        model::ADAPTERS,
        permission::ADAPTERS,
        runtime::ADAPTERS,
        mcp::ADAPTERS,
        language_service::ADAPTERS,
        task_jobs::ADAPTERS,
        team::ADAPTERS,
        session_management::ADAPTERS,
        hook_management::ADAPTERS,
    ] {
        for &(name, adapter) in group {
            assert!(
                adapters.insert(name, adapter).is_none(),
                "duplicate SDK event adapter: {name}"
            );
        }
    }
    adapters
});

pub(super) fn convert(frame: &SseOutputFrame) -> Result<SseWireFrame, SseOutputError> {
    match frame {
        SseOutputFrame::Data {
            event,
            fact_id,
            parent_session_id,
            global,
        } => data::convert(
            event,
            fact_id,
            parent_session_id.as_deref(),
            *global,
            EVENT_ADAPTERS.get(event.r#type.as_str()).copied(),
        ),
        SseOutputFrame::Connected { epoch, .. } => {
            let id = control_event_id("connected");
            Ok(server::connected(epoch, Some(&id)))
        }
        SseOutputFrame::Heartbeat { interval_ms } => {
            let id = control_event_id("heartbeat");
            Ok(server::heartbeat(*interval_ms, Some(&id)))
        }
        SseOutputFrame::Reset {
            reason,
            current_event_id,
            ..
        } => Ok(server::stream_reset(reason, current_event_id)),
        SseOutputFrame::Checkpoint { .. } => Err(SseOutputError::ConversionFailed),
    }
}

/// 控制帧不是账本事实，id 在转换入口按发射时刻生成：`evt_{kind}_{Unix 毫秒}`，
/// kind 为 "connected" / "heartbeat"。connected 每条流只发一次、心跳间隔最短
/// 5 秒，同一条流内的 id 不会重复；id 只补齐 SDK 契约的信封形状，不进入游标，
/// 客户端不得用它做 Last-Event-ID 续传。
fn control_event_id(kind: &str) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    format!("evt_{kind}_{millis}")
}

/// 把一条公开事件记录翻译成对外事件名与对外载荷。
///
/// 账本保存的是领域事件名（例如 `agent-runtime/loop.llm_chunk_received`）与业务载荷，
/// 对外事件名与载荷形态由契约规定（例如 `message.part.delta`）。SDK 的 SSE 输出
/// 已经在读侧做这层翻译；扩展事件通路原先直接转发账本原始记录，扩展收到的是
/// 契约未登记的领域事件名，会被边界校验丢弃。
///
/// 返回 `None` 表示这条记录没有对应的翻译，调用方按原样处理。
pub fn adapt_public_event(event: &PublicEventEnvelope) -> Option<(String, serde_json::Value)> {
    let visibility = event.visibility;
    if visibility != core_contracts::sse_event::EnvelopeVisibility::Public {
        return None;
    }
    let adapter = EVENT_ADAPTERS.get(event.r#type.as_str()).copied()?;
    adapter(event).ok().flatten().map(AdaptedEvent::into_parts)
}
