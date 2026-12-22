//! `task.*` 事件的 SDK 帧翻译。
//!
//! 信封路径的记录按完整业务属性落账：`_jobs_*` 路由与投递提示、结算时刻和
//! started-only 属性都留在载荷里，读侧剥掉后输出与旧闭包投影一致的形状。父会话身份
//! 按迁移定案留在业务载荷（`_jobs_parent_session_id`），记录层不再携带；翻译时在剥掉
//! 之前取值注入 `parentSessionID`，保持旧直通口径的 wire 形状。迁移前写入的记录不带
//! 信封来源（载荷已是剥好的形状），返回 `None` 交回直通，由直通口径注入 `sessionID`
//! 与 `parentSessionID`（值取记录层），wire 输出不变。

use super::{AdaptedEvent, EventAdapter};
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::SdkEventProperties;
use core_wire::events::task::{
    EventTaskNotificationProperties, EventTaskProgressProperties, EventTaskStartedProperties,
};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Map, Value};

pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("task.started", started),
    ("task.progress", progress),
    ("task.notification", notification),
];

/// 发布 `task.*` 信封的插件来源；契约的事件构造器固定写入，旧记录的合成信封没有。
const SOURCE: &str = "task-jobs";

/// 只在进程内传递的路由与投递提示；公开投影时剥掉。
const ROUTING_FIELDS: [&str; 2] = ["_jobs_parent_session_id", "_jobs_acknowledged"];

/// 只在进程内传递的内部属性（结算时刻）；公开投影时剥掉。
const INTERNAL_ATTRIBUTES: [&str; 1] = ["settled_at_ms"];

/// 只有 `task.started` 在 SDK 契约里声明的登记属性；终态事件公开投影时剥掉。
const STARTED_ONLY_ATTRIBUTES: [&str; 1] = ["parent_agent_id"];

/// SDK 的 `task.started`：公开载荷去掉路由与内部属性，父会话身份注入外层字段。
fn started(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate::<EventTaskStartedProperties>(event, false)
}

/// SDK 的 `task.progress`：与 `task.started` 同一口径的裁剪。
fn progress(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate::<EventTaskProgressProperties>(event, false)
}

/// SDK 的 `task.notification`：终态事件额外剥掉 started-only 属性。
fn notification(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate::<EventTaskNotificationProperties>(event, true)
}

fn translate<T: SdkEventProperties + serde::de::DeserializeOwned>(
    event: &PublicEventEnvelope,
    terminal: bool,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    // 信封来源由契约的事件构造器固定写入；旧闭包记录的合成信封没有来源，载荷已是
    // 剥好的形状，交回直通口径（外层注入 `sessionID` 与记录层的 `parentSessionID`）。
    if event.source.as_deref() != Some(SOURCE) {
        return Ok(None);
    }
    let mut properties: Map<String, Value> = event
        .properties
        .as_object()
        .cloned()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    // 父会话身份按迁移定案留在业务载荷：剥掉路由键之前取值，注入外层字段。
    let parent = match properties.get("_jobs_parent_session_id") {
        None => None,
        Some(Value::String(parent)) => Some(parent.clone()),
        Some(_) => return Err(SseOutputError::ConversionFailed),
    };
    for field in ROUTING_FIELDS {
        properties.remove(field);
    }
    for field in INTERNAL_ATTRIBUTES {
        properties.remove(field);
    }
    if terminal {
        // 终态事件不声明 started-only 属性，带出去会让严格消费方解析失败。
        for field in STARTED_ONLY_ATTRIBUTES {
            properties.remove(field);
        }
    }
    if let Some(parent) = parent {
        properties.insert("parentSessionID".into(), Value::String(parent));
    }
    let properties = serde_json::from_value::<T>(Value::Object(properties))
        .map_err(|_| SseOutputError::ConversionFailed)?;
    AdaptedEvent::new(properties).map(Some)
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/task_jobs.rs"]
mod tests;
