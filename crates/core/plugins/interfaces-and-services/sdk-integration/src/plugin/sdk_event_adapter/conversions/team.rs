//! `team.*` 事件的 SDK 帧翻译。
//!
//! 领域事件名与对外名相同（`team.member.status.changed` 等）：信封路径的新记录与
//! 迁移前旧闭包写入的记录共用一个键，由信封来源判别代际。旧闭包投影本就是
//! 「属性体直通 + 会话/进程路由」，没有字段整形，因此信封路径的载荷就是 wire
//! 属性体，翻译只按旧直通口径注入 `sessionID`（信封外层带会话时）。迁移前写入
//! 的记录不带信封来源、载荷已是同一形状，返回 `None` 交回直通口径，wire 输出
//! 不变。

use super::AdaptedEvent;
use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::SseOutputError;

/// 发布 `team.*` 信封的插件来源；旧闭包记录的合成信封没有来源。
const SOURCE: &str = "agent-team";

/// SDK 的 `team.member.status.changed`：属性体直通，注入 `sessionID`。
pub(super) fn status_changed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate(event)
}

/// SDK 的 `team.member.mode.changed`：与状态变化同一口径。
pub(super) fn mode_changed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate(event)
}

/// SDK 的 `team.member.terminated`：与状态变化同一口径。
pub(super) fn member_terminated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate(event)
}

/// SDK 的 `team.inbox.message`：进程级事实不带会话，载荷直通。
pub(super) fn inbox_message(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate(event)
}

/// SDK 的 `team.deleted`：进程级事实不带会话，载荷直通。
pub(super) fn deleted(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    translate(event)
}

/// 五条 `team.*` 共用一条翻译：载荷是 wire 属性体，外层带会话时注入 `sessionID`。
fn translate(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    // 信封来源由发射出口固定写入；旧闭包记录的合成信封没有来源，载荷已是同一
    // 形状，交回直通口径（外层同样注入 `sessionID`），wire 输出不变。
    if event.source.as_deref() != Some(SOURCE) {
        return Ok(None);
    }
    let mut properties: serde_json::Map<String, serde_json::Value> = event
        .properties
        .as_object()
        .cloned()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    // 与旧直通口径一致：信封外层带会话时把 `sessionID` 注入对外载荷。发射侧的
    // 属性体本就带同值字段，注入是幂等的；会话级三类的值因此与旧闭包投影相同。
    if let Some(session_id) = &event.session_id {
        properties.insert("sessionID".into(), serde_json::json!(session_id));
    }
    Ok(Some(AdaptedEvent::from_parts(
        event.r#type.clone(),
        serde_json::Value::Object(properties),
    )))
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/team.rs"]
mod tests;
