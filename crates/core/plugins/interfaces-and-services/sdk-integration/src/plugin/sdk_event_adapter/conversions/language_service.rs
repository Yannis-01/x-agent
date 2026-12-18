//! `lsp.updated` 事件的 SDK 帧翻译。
//!
//! 信封路径的记录按序列化后的领域属性（目录、状态、原因）落账，读侧剥掉目录、
//! 校验状态取值，输出与旧闭包投影一致的载荷：`status` 与 `error` 两个键，
//! `error` 无内容时保持 `null`。工作区级事实不带会话，载荷不注入 `sessionID`。
//! 迁移前写入的记录载荷已是整形后的形状（没有 `workspace` 键），返回 `None`
//! 交回直通口径，由外层补 `sessionID`，wire 输出不变。

use super::AdaptedEvent;
use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Map, Value, json};

/// 对外载荷里合法的状态取值；领域枚举的序列化必须落在这个词表内。
const WIRE_STATUSES: [&str; 4] = ["initialized", "reinitializing", "shutdown", "failed"];

/// SDK 的 `lsp.updated`：状态与原因，目录只用于路由不进载荷。
///
/// 带目录键的载荷来自信封路径：剥掉目录、校验状态词表，输出与旧闭包投影一致的
/// 形状（`error` 键始终在场，无内容时为 `null`）。工作区级事实不带会话，载荷不注入
/// `sessionID`。没有目录键的载荷是迁移前写入的整形记录，返回 `None` 交回直通口径。
pub(super) fn updated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source: &Map<String, Value> = event
        .properties
        .as_object()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    if !source.contains_key("workspace") {
        return Ok(None);
    }
    let status = source
        .get("status")
        .and_then(Value::as_str)
        .filter(|status| WIRE_STATUSES.contains(status))
        .ok_or(SseOutputError::ConversionFailed)?;
    let error = match source.get("error") {
        None | Some(Value::Null) => Value::Null,
        Some(value @ Value::String(_)) => value.clone(),
        Some(_) => return Err(SseOutputError::ConversionFailed),
    };
    Ok(Some(AdaptedEvent::from_parts(
        "lsp.updated",
        json!({"status": status, "error": error}),
    )))
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/language_service.rs"]
mod tests;
