//! 消息事件的 SDK 输出：把会话侧的消息结构收敛成 SDK 的消息结构。
//!
//! `message.removed` 的 `info` 直接沿用会话消息的投影：用户角色（含工具结果、附件）带上 `parentID`，
//! 助手角色在没有父消息时把 `parentID` 写成 `null`。SDK 的 `UserMessage` / `AssistantMessage` 都
//! 禁止未知字段，`UserMessage` 根本没有 `parentID`，而 `parentID` 只接受字符串，因此这类载荷会让
//! 整帧解码失败，客户端只能丢弃。适配器按角色改写 `info`，保证输出的每一帧都能被 SDK 解码。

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

fn text<'a>(source: &'a Map<String, Value>, key: &str) -> Result<&'a str, SseOutputError> {
    source
        .get(key)
        .and_then(Value::as_str)
        .ok_or(SseOutputError::InvalidEnvelope)
}

/// SDK 的 `message.removed`：会话标识、消息标识与可选的消息结构。
///
/// 消息标识是删除通知的必需字段；`info` 只是可选的展示信息，没有可用的线上结构时只发标识。
pub(super) fn removed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = source(event)?;
    let session_id = event
        .session_id
        .clone()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    let mut properties = Map::new();
    properties.insert("sessionID".into(), json!(session_id));
    properties.insert("messageID".into(), json!(text(source, "messageID")?));
    if let Some(info) = removable_info(source.get("info")) {
        properties.insert("info".into(), info);
    }
    Ok(Some(AdaptedEvent {
        sdk_type: "message.removed",
        properties: Value::Object(properties),
    }))
}

/// 把要删除的消息结构改写成语义等价的 SDK 结构；没有对应的线上结构时返回 `None`。
///
/// 用户角色的结构里没有 `parentID` 字段，助手角色的 `parentID` 只接受字符串：两种情况下移除该键，
/// 其余字段原样保留。
fn removable_info(info: Option<&Value>) -> Option<Value> {
    let mut info = info?.as_object()?.clone();
    match info.get("role").and_then(Value::as_str)? {
        // 用户角色的线上结构里没有 `parentID`。
        "user" => {
            info.remove("parentID");
        }
        "assistant" => {
            // 助手角色的 `parentID` 只接受消息标识：没有父消息时省略它，而不是写 `null`。
            if !info.get("parentID").is_some_and(Value::is_string) {
                info.remove("parentID");
            }
        }
        // 没有可表达的消息头（system 等角色）：这条通知只带消息标识。
        _ => return None,
    }
    Some(Value::Object(info))
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/message.rs"]
mod tests;
