//! 权限事件的 SDK 输出：把规范事件的下划线属性转换成 SDK 约定的字段。
//!
//! 新格式的请求事件带 `request_id`，模式和规则事件带 `revision`；没有这些键的载荷是升级前写入的
//! SDK 格式记录，由调用方原样输出。带适配器的事件只输出 SDK 契约里声明的字段。
use super::{AdaptedEvent, EventAdapter};
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::permission::{
    EventPermissionAskedProperties, EventPermissionAskedPropertiesTool,
    EventPermissionModeChangedProperties, EventPermissionRepliedProperties,
    EventPermissionRulesUpdatedProperties, EventPermissionTimeoutProperties,
};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

// 旧记录使用 SDK 名称，新记录使用领域名称，审批结果共用 replied。
pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("permission.asked", asked),
    ("permission.replied", replied),
    ("permission.timeout", timeout),
    ("permission.mode_changed", mode_changed),
    ("permission.rules_updated", rules_updated),
    ("permission/session.mode_changed", mode_changed),
    ("permission/rules.updated", rules_updated),
    ("permission-approval/request.asked", asked),
    ("permission-approval/request.timed_out", timeout),
    ("permission-approval/request.resolved", replied),
    ("permission-approval/request.effect_resolved", replied),
];

fn source(event: &PublicEventEnvelope) -> Result<&Map<String, Value>, SseOutputError> {
    event
        .properties
        .as_object()
        .ok_or(SseOutputError::InvalidEnvelope)
}
/// SDK 要求带会话字段的权限事件：会话标识取自事件外层。
fn session(event: &PublicEventEnvelope) -> Result<String, SseOutputError> {
    event
        .session_id
        .clone()
        .ok_or(SseOutputError::InvalidEnvelope)
}
fn text<'a>(source: &'a Map<String, Value>, key: &str) -> Result<&'a str, SseOutputError> {
    source
        .get(key)
        .and_then(Value::as_str)
        .ok_or(SseOutputError::ConversionFailed)
}
fn strings(source: &Map<String, Value>, key: &str) -> Result<Vec<String>, SseOutputError> {
    source
        .get(key)
        .and_then(Value::as_array)
        .ok_or(SseOutputError::ConversionFailed)?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or(SseOutputError::ConversionFailed)
        })
        .collect()
}
fn object(
    source: &Map<String, Value>,
    key: &str,
) -> Result<BTreeMap<String, Value>, SseOutputError> {
    source
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .map(|map| map.into_iter().collect())
        .ok_or(SseOutputError::ConversionFailed)
}

/// 可选对象：字段缺省或为 Null 时返回 None，存在但不是对象则视为转换失败。

fn optional_object(
    source: &Map<String, Value>,
    key: &str,
) -> Result<Option<BTreeMap<String, Value>>, SseOutputError> {
    match source.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())),
        Some(_) => Err(SseOutputError::ConversionFailed),
    }
}
/// SDK 的 `permission.timeout`：请求标识和原因。请求标识兼容新格式的 `request_id` 和两种历史写法。
fn timeout(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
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
    AdaptedEvent::new(EventPermissionTimeoutProperties {
        request_id: request_id.to_owned(),
        reason: reason.to_owned(),
        extras: optional_object(source, "extras")?,
    })
    .map(Some)
}
/// SDK 的 `permission.asked`：请求标识、工具名、匹配模式、“始终允许”规则、工具参数和工具定位。
fn asked(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    if !source.contains_key("request_id") {
        return Ok(None);
    }
    let tool = source
        .get("message_id")
        .and_then(Value::as_str)
        .zip(source.get("call_id").and_then(Value::as_str))
        .map(|(message_id, call_id)| EventPermissionAskedPropertiesTool {
            message_id: message_id.to_owned(),
            call_id: call_id.to_owned(),
        });
    AdaptedEvent::new(EventPermissionAskedProperties {
        id: text(source, "request_id")?.to_owned(),
        session_id: session(event)?,
        permission: text(source, "tool")?.to_owned(),
        patterns: strings(source, "patterns")?,
        always: strings(source, "always")?,
        metadata: object(source, "input")?,
        tool,
        extras: optional_object(source, "extras")?,
        // 危险标记由审批插件按工具和命令判定；只有 Bash 和 PowerShell 的询问才带。
        is_danger: match source.get("is_danger") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(is_danger)) => Some(*is_danger),
            Some(_) => return Err(SseOutputError::ConversionFailed),
        },
    })
    .map(Some)
}
/// SDK 的 `permission.replied`：请求标识、回复，以及实际生效的回复。
///
/// 来源有两种：请求结束事件，以及其后的长期授权结果事件。用户选择“始终允许”时，结束事件不带实际
/// 生效的回复，要等长期授权结果确定后由结果事件给出；批准一次和拒绝没有长期授权，实际生效的回复
/// 就是用户的回复。
fn replied(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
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
    AdaptedEvent::new(EventPermissionRepliedProperties {
        session_id: session(event)?,
        request_id: text(source, "request_id")?.to_owned(),
        reply: serde_json::from_value(reply.into())
            .map_err(|_| SseOutputError::ConversionFailed)?,
        effective_reply: effective
            .map(|s| serde_json::from_value(s.into()))
            .transpose()
            .map_err(|_| SseOutputError::ConversionFailed)?,
        extras: optional_object(source, "extras")?,
    })
    .map(Some)
}
/// SDK 的 `permission.mode_changed`：切换后的模式。事件只在切换成功后发出，模式一定可用。
fn mode_changed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    if !source.contains_key("revision") {
        return Ok(None);
    }
    AdaptedEvent::new(EventPermissionModeChangedProperties {
        session_id: session(event)?,
        mode: text(source, "mode")?.to_owned(),
        available: Some(true),
        unavailable_reason: None,
        extras: optional_object(source, "extras")?,
    })
    .map(Some)
}
/// SDK 的 `permission.rules_updated`：按来源分组的允许、拒绝和询问规则。
fn rules_updated(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    if !source.contains_key("revision") {
        return Ok(None);
    }
    AdaptedEvent::new(EventPermissionRulesUpdatedProperties {
        session_id: session(event)?,
        allow_rules: object(source, "allow_rules")?,
        deny_rules: object(source, "deny_rules")?,
        ask_rules: Some(object(source, "ask_rules")?),
        extras: optional_object(source, "extras")?,
    })
    .map(Some)
}
#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/permission.rs"]
mod tests;
