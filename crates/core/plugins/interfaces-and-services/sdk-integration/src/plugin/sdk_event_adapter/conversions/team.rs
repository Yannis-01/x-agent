//! `agent-team` 已按 SDK 属性类型发布事件，外层会话标识只用于路由。
//! 没有来源的旧记录仍交由直通路径处理。

use super::{AdaptedEvent, EventAdapter};
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::team::{
    EventTeamDeletedProperties, EventTeamInboxMessageProperties,
    EventTeamMemberModeChangedProperties, EventTeamMemberStatusChangedProperties,
    EventTeamMemberTerminatedProperties,
};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde::Deserialize;

pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("team.member.status.changed", status_changed),
    ("team.member.mode.changed", mode_changed),
    ("team.member.terminated", member_terminated),
    ("team.inbox.message", inbox_message),
    ("team.deleted", deleted),
];

/// 发布 `team.*` 信封的插件来源；旧闭包记录的合成信封没有来源。
const SOURCE: &str = "agent-team";

fn team_properties(
    event: &PublicEventEnvelope,
) -> Result<Option<&serde_json::Value>, SseOutputError> {
    if event.source.as_deref() != Some(SOURCE) {
        return Ok(None);
    }
    if !event.properties.is_object() {
        return Err(SseOutputError::InvalidEnvelope);
    }
    Ok(Some(&event.properties))
}

/// SDK 的 `team.member.status.changed`：保留属性体中的 `sessionID`。
fn status_changed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let Some(properties) = team_properties(event)? else {
        return Ok(None);
    };
    AdaptedEvent::new(
        EventTeamMemberStatusChangedProperties::deserialize(properties)
            .map_err(|_| SseOutputError::InvalidEnvelope)?,
    )
    .map(Some)
}

/// SDK 的 `team.member.mode.changed`：与状态变化同一口径。
fn mode_changed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let Some(properties) = team_properties(event)? else {
        return Ok(None);
    };
    AdaptedEvent::new(
        EventTeamMemberModeChangedProperties::deserialize(properties)
            .map_err(|_| SseOutputError::InvalidEnvelope)?,
    )
    .map(Some)
}

/// SDK 的 `team.member.terminated`：与状态变化同一口径。
fn member_terminated(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let Some(properties) = team_properties(event)? else {
        return Ok(None);
    };
    AdaptedEvent::new(
        EventTeamMemberTerminatedProperties::deserialize(properties)
            .map_err(|_| SseOutputError::InvalidEnvelope)?,
    )
    .map(Some)
}

/// SDK 的 `team.inbox.message`：进程级事实不带会话，载荷直通。
fn inbox_message(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let Some(properties) = team_properties(event)? else {
        return Ok(None);
    };
    AdaptedEvent::new(
        EventTeamInboxMessageProperties::deserialize(properties)
            .map_err(|_| SseOutputError::InvalidEnvelope)?,
    )
    .map(Some)
}

/// SDK 的 `team.deleted`：进程级事实不带会话，载荷直通。
fn deleted(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let Some(properties) = team_properties(event)? else {
        return Ok(None);
    };
    AdaptedEvent::new(
        EventTeamDeletedProperties::deserialize(properties)
            .map_err(|_| SseOutputError::InvalidEnvelope)?,
    )
    .map(Some)
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/team.rs"]
mod tests;
