//! `session.hook_*` 事件的 SDK 帧翻译。
//!
//! 信封路径的记录按领域载荷落账（snake_case 键、`Option` 序列化为 null、`exit_code`
//! 整数）；读侧改出与旧直写投影一致的 wire 形状：键换 camelCase（`sessionID`/
//! `hookId`/…）、空值省略、`exitCode` 换浮点（旧投影
//! `EventSessionHookExecutionProperties` 的口径）。旧直写口写入的记录不带信封来源
//! 且载荷已是 wire 形状，返回 `None` 交回直通口径（外层注入 `sessionID`，值与旧
//! 投影一致）。

use super::AdaptedEvent;
use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Map, Value};

/// 发布 `session.hook_*` 信封的插件来源；契约的事件构造器固定写入，旧记录的合成信封没有。
const SOURCE: &str = "hook-management";

/// `session.hook_execution` 的必填字段：领域键 → wire 键。
const EXECUTION_REQUIRED: [(&str, &str); 4] = [
    ("hook_id", "hookId"),
    ("hook_name", "hookName"),
    ("hook_event", "hookEvent"),
    ("event_type", "eventType"),
];

/// `session.hook_execution` 的可省略字段（值为 null 时省略）。
const EXECUTION_OPTIONAL: [(&str, &str); 5] = [
    ("session_id", "sessionID"),
    ("output", "output"),
    ("stdout", "stdout"),
    ("stderr", "stderr"),
    ("outcome", "outcome"),
];

/// `session.hook_execution` 的整数改浮点字段。
const EXECUTION_FLOAT: [(&str, &str); 1] = [("exit_code", "exitCode")];

/// `session.hook_output` 的必填字段。
const OUTPUT_REQUIRED: [(&str, &str); 2] = [("source", "source"), ("succeeded", "succeeded")];

/// `session.hook_output` 的可省略字段。
const OUTPUT_OPTIONAL: [(&str, &str); 4] = [
    ("session_id", "sessionID"),
    ("output", "output"),
    ("command", "command"),
    ("blocked", "blocked"),
];

/// SDK 的 `session.hook_execution`：领域载荷改出 wire 形状，事件名不变。
pub(super) fn hook_execution(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate(event, &EXECUTION_REQUIRED, &EXECUTION_OPTIONAL, &EXECUTION_FLOAT)
}

/// SDK 的 `session.hook_output`：同一口径的改写，事件名不变。
pub(super) fn hook_output(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate(event, &OUTPUT_REQUIRED, &OUTPUT_OPTIONAL, &[])
}

/// 信封来源固定由契约的事件构造器写入；旧直写记录的合成信封没有来源，载荷已是
/// wire 形状，交回直通口径。
fn translate(
    event: &PublicEventEnvelope,
    required: &[(&str, &str)],
    optional: &[(&str, &str)],
    float: &[(&str, &str)],
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if event.source.as_deref() != Some(SOURCE) {
        return Ok(None);
    }
    let source: &Map<String, Value> = event
        .properties
        .as_object()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    let mut properties = Map::new();
    for (domain, wire) in required {
        // 必填字段缺失或为 null 说明记录损坏。
        let value = source
            .get(*domain)
            .filter(|value| !value.is_null())
            .ok_or(SseOutputError::InvalidEnvelope)?;
        properties.insert((*wire).into(), value.clone());
    }
    for (domain, wire) in optional {
        match source.get(*domain) {
            None | Some(Value::Null) => {}
            Some(value) => {
                properties.insert((*wire).into(), value.clone());
            }
        }
    }
    for (domain, wire) in float {
        match source.get(*domain) {
            None | Some(Value::Null) => {}
            Some(Value::Number(number)) => {
                let as_float = number.as_f64().ok_or(SseOutputError::InvalidEnvelope)?;
                properties.insert((*wire).into(), serde_json::json!(as_float));
            }
            Some(_) => return Err(SseOutputError::InvalidEnvelope),
        }
    }
    // 领域载荷是强类型序列化；未知键说明记录损坏，拒绝而不是静默丢弃字段。
    let known: std::collections::HashSet<&str> = required
        .iter()
        .chain(optional)
        .chain(float)
        .map(|(domain, _)| *domain)
        .collect();
    if source.keys().any(|key| !known.contains(key.as_str())) {
        return Err(SseOutputError::InvalidEnvelope);
    }
    Ok(Some(AdaptedEvent::from_parts(
        event.r#type.clone(),
        Value::Object(properties),
    )))
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/hook_management.rs"]
mod tests;
