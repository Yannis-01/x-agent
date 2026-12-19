//! `session.hook_*` 事件的 SDK 帧翻译。
//!
//! 信封路径的记录按领域载荷落账（snake_case 键、`Option` 序列化为 null、`exit_code`
//! 整数）；读侧改出与旧直写投影一致的 wire 形状：键换 camelCase（`sessionID`/
//! `hookId`/…）、空值省略、`exitCode` 换浮点（旧投影
//! `EventSessionHookExecutionProperties` 的口径）。旧直写口写入的记录不带信封来源
//! 且载荷已是 wire 形状，返回 `None` 交回直通口径（外层注入 `sessionID`，值与旧
//! 投影一致）。

use super::{AdaptedEvent, EventAdapter};
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::session::{
    EventSessionHookExecutionProperties, EventSessionHookOutputProperties,
};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde::Deserialize;

pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("session.hook_execution", hook_execution),
    ("session.hook_output", hook_output),
];

const SOURCE: &str = "hook-management";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookExecution {
    session_id: Option<String>,
    hook_id: String,
    hook_name: String,
    hook_event: String,
    event_type: String,
    output: Option<String>,
    stdout: Option<String>,
    stderr: Option<String>,
    exit_code: Option<f64>,
    outcome: Option<String>,
}

fn hook_execution(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if event.source.as_deref() != Some(SOURCE) {
        return Ok(None);
    }
    if !event.properties.is_object() {
        return Err(SseOutputError::InvalidEnvelope);
    }
    let input = HookExecution::deserialize(&event.properties)
        .map_err(|_| SseOutputError::InvalidEnvelope)?;
    AdaptedEvent::new(EventSessionHookExecutionProperties {
        session_id: input.session_id,
        hook_id: input.hook_id,
        hook_name: input.hook_name,
        hook_event: input.hook_event,
        event_type: input.event_type,
        output: input.output,
        stdout: input.stdout,
        stderr: input.stderr,
        exit_code: input.exit_code,
        outcome: input.outcome,
    })
    .map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookOutput {
    session_id: Option<String>,
    source: String,
    output: Option<String>,
    succeeded: bool,
    command: Option<String>,
    blocked: Option<bool>,
}

fn hook_output(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if event.source.as_deref() != Some(SOURCE) {
        return Ok(None);
    }
    if !event.properties.is_object() {
        return Err(SseOutputError::InvalidEnvelope);
    }
    let input =
        HookOutput::deserialize(&event.properties).map_err(|_| SseOutputError::InvalidEnvelope)?;
    AdaptedEvent::new(EventSessionHookOutputProperties {
        session_id: input.session_id,
        source: input.source,
        output: input.output,
        succeeded: input.succeeded,
        command: input.command,
        blocked: input.blocked,
    })
    .map(Some)
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/hook_management.rs"]
mod tests;
