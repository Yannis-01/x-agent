//! 权限事件的 SDK 输出：把规范事件的下划线属性转换成 SDK 约定的字段。
//!
//! 新格式的请求事件带 `request_id`，模式和规则事件带 `revision`；没有这些键的载荷是升级前写入的
//! SDK 格式记录，由调用方原样输出。带适配器的事件只输出 SDK 契约里声明的字段。

use super::AdaptedEvent;
use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Map, Value, json};

fn source(event: &PublicEventEnvelope) -> Result<&Map<String, Value>, SseOutputError> {
    event
        .properties
        .as_object()
        .ok_or(SseOutputError::InvalidEnvelope)
}

/// SDK 要求带会话字段的权限事件：会话标识取自事件外层。
fn session(event: &PublicEventEnvelope) -> Result<Value, SseOutputError> {
    event
        .session_id
        .clone()
        .map(|session_id| json!(session_id))
        .ok_or(SseOutputError::InvalidEnvelope)
}

fn text<'a>(source: &'a Map<String, Value>, key: &str) -> Result<&'a str, SseOutputError> {
    source
        .get(key)
        .and_then(Value::as_str)
        .ok_or(SseOutputError::ConversionFailed)
}

fn array<'a>(source: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>, SseOutputError> {
    source
        .get(key)
        .and_then(Value::as_array)
        .ok_or(SseOutputError::ConversionFailed)
}

fn object<'a>(
    source: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a Map<String, Value>, SseOutputError> {
    source
        .get(key)
        .and_then(Value::as_object)
        .ok_or(SseOutputError::ConversionFailed)
}

/// SDK 的 `permission.timeout`：请求标识和原因。请求标识兼容新格式的 `request_id` 和两种历史写法。
pub(super) fn timeout(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    let request_id = ["request_id", "requestId", "requestID"]
        .into_iter()
        .filter_map(|key| source.get(key))
        .find_map(Value::as_str)
        .ok_or(SseOutputError::InvalidEnvelope)?;
    let reason = source
        .get("reason")
        .and_then(Value::as_str)
        .ok_or(SseOutputError::InvalidEnvelope)?;
    Ok(Some(AdaptedEvent {
        sdk_type: "permission.timeout",
        properties: json!({"requestId": request_id, "reason": reason}),
    }))
}

/// SDK 的 `permission.asked`：请求标识、工具名、匹配模式、“始终允许”规则、工具参数和工具定位。
pub(super) fn asked(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    if !source.contains_key("request_id") {
        return Ok(None);
    }
    let mut properties = Map::new();
    properties.insert("id".into(), text(source, "request_id")?.into());
    properties.insert("permission".into(), text(source, "tool")?.to_owned().into());
    properties.insert("patterns".into(), array(source, "patterns")?.clone().into());
    properties.insert("always".into(), array(source, "always")?.clone().into());
    properties.insert("metadata".into(), object(source, "input")?.clone().into());
    // SDK 要求工具定位同时带消息标识和调用标识，缺任何一个都不输出。
    if let (Some(message_id), Some(call_id)) = (
        source.get("message_id").and_then(Value::as_str),
        source.get("call_id").and_then(Value::as_str),
    ) {
        properties.insert(
            "tool".into(),
            json!({"messageID": message_id, "callID": call_id}),
        );
    }
    properties.insert("sessionID".into(), session(event)?);
    Ok(Some(AdaptedEvent {
        sdk_type: "permission.asked",
        properties: Value::Object(properties),
    }))
}

/// SDK 的 `permission.replied`：请求标识、回复，以及实际生效的回复。
///
/// 来源有两种：请求结束事件，以及其后的长期授权结果事件。用户选择“始终允许”时，结束事件不带实际
/// 生效的回复，要等长期授权结果确定后由结果事件给出；批准一次和拒绝没有长期授权，实际生效的回复
/// 就是用户的回复。
pub(super) fn replied(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    if !source.contains_key("request_id") {
        return Ok(None);
    }
    let outcome = text(source, "outcome")?;
    let effect_outcome = matches!(outcome, "applied" | "not_applied" | "outcome_unknown");
    let reply = match source.get("reply") {
        // 长期授权结果事件对应用户选择了“始终允许”。
        None if effect_outcome => "always",
        // 到期和取消没有用户回复，按拒绝通知。
        None => "reject",
        Some(Value::String(reply)) => reply,
        Some(_) => return Err(SseOutputError::ConversionFailed),
    };
    let effective = source
        .get("effective_reply")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| match reply {
            "once" => Some("once".to_owned()),
            "reject" => Some("reject".to_owned()),
            _ => None,
        });
    let mut properties = Map::new();
    properties.insert("sessionID".into(), session(event)?);
    properties.insert(
        "requestID".into(),
        text(source, "request_id")?.to_owned().into(),
    );
    properties.insert("reply".into(), reply.to_owned().into());
    if let Some(effective) = effective {
        properties.insert("effective_reply".into(), effective.into());
    }
    Ok(Some(AdaptedEvent {
        sdk_type: "permission.replied",
        properties: Value::Object(properties),
    }))
}

/// SDK 的 `permission.mode_changed`：切换后的模式。事件只在切换成功后发出，模式一定可用。
pub(super) fn mode_changed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    if !source.contains_key("revision") {
        return Ok(None);
    }
    Ok(Some(AdaptedEvent {
        sdk_type: "permission.mode_changed",
        properties: json!({
            "sessionID": session(event)?,
            "mode": text(source, "mode")?,
            "available": true,
        }),
    }))
}

/// SDK 的 `permission.rules_updated`：按来源分组的允许、拒绝和询问规则。
pub(super) fn rules_updated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    if !source.contains_key("revision") {
        return Ok(None);
    }
    let mut properties = Map::new();
    properties.insert("sessionID".into(), session(event)?);
    for (key, wire) in [
        ("allow_rules", "allowRules"),
        ("deny_rules", "denyRules"),
        ("ask_rules", "askRules"),
    ] {
        properties.insert(wire.into(), object(source, key)?.clone().into());
    }
    Ok(Some(AdaptedEvent {
        sdk_type: "permission.rules_updated",
        properties: Value::Object(properties),
    }))
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/permission.rs"]
mod tests;
