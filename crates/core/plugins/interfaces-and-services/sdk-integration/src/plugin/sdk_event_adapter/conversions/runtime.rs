//! 领域事件信封的读侧转换：账本里 `agent-runtime/...` 的记录在这里翻成 SDK 帧。
//!
//! journal 保存的是信封（领域事件名＋业务载荷），不是对外格式；客户端读到
//! 这类记录时由本模块反序列化业务载荷、复用 wire 投影生成 SDK 帧。旧记录
//! （迁移前直接写入的 wire 名）不经过这里，由分发处保持原样输出。
//!
//! 投影无输出的记录（被跳过、结果未知的工具调用）以 [`SseOutputError::InvalidEnvelope`]
//! 返回，读取侧跳过这条记录：重试也不可能得到不同的结果。

use crate::plugin::sdk_event_adapter::{
    file_edited_properties, file_watcher_updated_properties, live_token_properties,
    live_tool_phase_properties, part_delta, part_updated, tool_call_part_updated,
    tool_progress_properties,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde::Deserialize;

use super::AdaptedEvent;

/// 反序列化业务载荷；失败说明记录损坏，跳过且不重试。
fn payload<P>(event: &PublicEventEnvelope) -> Result<P, SseOutputError>
where
    P: for<'de> Deserialize<'de>,
{
    serde_json::from_value(event.properties.clone()).map_err(|_| SseOutputError::InvalidEnvelope)
}

/// 信封时间戳换算成 Unix 纪元起的毫秒数；解析失败按 0 处理。
fn time_ms(event: &PublicEventEnvelope) -> f64 {
    time::OffsetDateTime::parse(
        &event.timestamp,
        &time::format_description::well_known::Rfc3339,
    )
    .map(|moment| moment.unix_timestamp() as f64 * 1000.0 + f64::from(moment.millisecond()))
    .unwrap_or_default()
}

/// 序列化 wire 属性；wire 类型都实现 `Serialize`，失败按转换失败处理。
fn properties(wire: impl serde::Serialize) -> Result<serde_json::Value, SseOutputError> {
    serde_json::to_value(wire).map_err(|_| SseOutputError::ConversionFailed)
}

/// `agent-runtime/loop.llm_chunk_received` → `message.part.delta`。
pub(super) fn llm_chunk_received(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LlmChunkReceived = payload(event)?;
    Ok(Some(AdaptedEvent {
        sdk_type: "message.part.delta",
        properties: properties(part_delta(&payload))?,
    }))
}

/// `agent-runtime/loop.llm_block_received` → `message.part.updated`。
pub(super) fn llm_block_received(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LlmBlockReceived = payload(event)?;
    match part_updated(&payload, time_ms(event)) {
        Some(wire) => Ok(Some(AdaptedEvent {
            sdk_type: "message.part.updated",
            properties: properties(wire)?,
        })),
        None => Err(SseOutputError::InvalidEnvelope),
    }
}

/// `agent-runtime/loop.tool_call_completed` → `message.part.updated`；被跳过和
/// 结果未知没有对应的 wire 形态，跳过这条记录。
pub(super) fn tool_call_completed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallCompleted = payload(event)?;
    match tool_call_part_updated(&payload, time_ms(event)) {
        Some(wire) => Ok(Some(AdaptedEvent {
            sdk_type: "message.part.updated",
            properties: properties(wire)?,
        })),
        None => Err(SseOutputError::InvalidEnvelope),
    }
}

/// `agent-runtime/loop.tool_call_progress` → `session.next.tool.progress`。
pub(super) fn tool_call_progress(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallProgress = payload(event)?;
    Ok(Some(AdaptedEvent {
        sdk_type: "session.next.tool.progress",
        properties: properties(tool_progress_properties(&payload, time_ms(event)))?,
    }))
}

/// `agent-runtime/loop.tool_file_edited` → `file.edited`。
pub(super) fn tool_file_edited(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallFileEdit = payload(event)?;
    Ok(Some(AdaptedEvent {
        sdk_type: "file.edited",
        properties: properties(file_edited_properties(&payload))?,
    }))
}

/// `agent-runtime/loop.tool_file_watcher_updated` → `file.watcher.updated`。
pub(super) fn tool_file_watcher_updated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallFileEdit = payload(event)?;
    Ok(Some(AdaptedEvent {
        sdk_type: "file.watcher.updated",
        properties: properties(file_watcher_updated_properties(&payload))?,
    }))
}

/// `agent-runtime/loop.live_token` → `message.part.delta` 的实时形态。
pub(super) fn live_token(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LiveToken = payload(event)?;
    Ok(Some(AdaptedEvent {
        sdk_type: "message.part.delta",
        properties: live_token_properties(&payload, &event.timestamp),
    }))
}

/// `agent-runtime/loop.live_tool_phase` → `message.part.updated` 的实时形态。
pub(super) fn live_tool_phase(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LiveToolPhase = payload(event)?;
    Ok(Some(AdaptedEvent {
        sdk_type: "message.part.updated",
        properties: live_tool_phase_properties(&payload, &event.timestamp),
    }))
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/runtime.rs"]
mod tests;
