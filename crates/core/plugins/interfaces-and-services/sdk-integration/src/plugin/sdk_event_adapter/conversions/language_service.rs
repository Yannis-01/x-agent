//! `lsp.updated` 事件的 SDK 帧翻译。
//!
//! 信封路径的记录按序列化后的领域属性（目录、状态、原因）落账，读侧剥掉目录、
//! 校验状态取值，输出与旧闭包投影一致的载荷：`status` 与 `error` 两个键，
//! `error` 无内容时保持 `null`。工作区级事实不带会话，载荷不注入 `sessionID`。
//! 迁移前写入的记录载荷已是整形后的形状（没有 `workspace` 键），返回 `None`
//! 交回直通口径，由外层补 `sessionID`，wire 输出不变。

use super::{AdaptedEvent, EventAdapter};
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::lsp::{EventLspUpdatedProperties, EventLspUpdatedPropertiesStatus};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Map, Value, json};

pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[("lsp.updated", updated)];

/// SDK 的 `lsp.updated`：状态与原因，目录只用于路由不进载荷。
///
/// 带目录键的载荷来自信封路径：剥掉目录、校验状态词表，输出与旧闭包投影一致的
/// 形状（`error` 键始终在场，无内容时为 `null`）。工作区级事实不带会话，载荷不注入
/// `sessionID`。没有目录键的载荷是迁移前写入的整形记录，返回 `None` 交回直通口径。
fn updated(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source: &Map<String, Value> = event
        .properties
        .as_object()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    if !source.contains_key("workspace") {
        return Ok(None);
    }
    let status = serde_json::from_value::<EventLspUpdatedPropertiesStatus>(
        source
            .get("status")
            .filter(|value| value.is_string())
            .ok_or(SseOutputError::ConversionFailed)?
            .clone(),
    )
    .map_err(|_| SseOutputError::ConversionFailed)?;
    match source.get("error") {
        Some(Value::String(error)) => AdaptedEvent::new(EventLspUpdatedProperties {
            status,
            error: Some(error.clone()),
        })
        .map(Some),
        // SDK 会省略 None，旧客户端需要显式的 null。
        None | Some(Value::Null) => Ok(Some(AdaptedEvent::from_parts(
            "lsp.updated",
            json!({"status": status, "error": null}),
        ))),
        Some(_) => Err(SseOutputError::ConversionFailed),
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/language_service.rs"]
mod tests;
