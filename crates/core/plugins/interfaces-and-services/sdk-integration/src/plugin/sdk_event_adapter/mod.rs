//! SDK 事件的公开投影和 SSE 兼容输出。
mod adapted {
    use core_wire::events::SdkEventProperties;
    use sdk_integration_contracts::services::sse_output::SseOutputError;
    use serde_json::Value;

    pub(super) struct AdaptedEvent {
        sdk_type: String,
        properties: Value,
    }

    impl AdaptedEvent {
        pub(super) fn new(properties: impl SdkEventProperties) -> Result<Self, SseOutputError> {
            let Value::String(sdk_type) = serde_json::to_value(properties.event_type())
                .map_err(|_| SseOutputError::ConversionFailed)?
            else {
                return Err(SseOutputError::ConversionFailed);
            };
            let properties =
                serde_json::to_value(properties).map_err(|_| SseOutputError::ConversionFailed)?;
            Ok(Self {
                sdk_type,
                properties,
            })
        }

        pub(super) fn into_parts(self) -> (String, Value) {
            (self.sdk_type, self.properties)
        }
    }
}

mod conversions;

pub use conversions::adapt_public_event;

use cordis_plugin_sdk::GenerationCancellation;
use sdk_integration_contracts::services::sse_output::{
    SseOutputAdapter, SseOutputError, SseOutputFrame, SseOutputService, SseWireFrame,
};
use std::sync::Arc;

pub use super::public_events::PublicEventAdaptersPlugin as PublicEventAdapterPlugin;

pub(super) fn output_service(generation: GenerationCancellation) -> SseOutputService {
    SseOutputService(Arc::new(LegacyOutput { generation }))
}

struct LegacyOutput {
    generation: GenerationCancellation,
}

impl SseOutputAdapter for LegacyOutput {
    fn convert(&self, frame: &SseOutputFrame) -> Result<SseWireFrame, SseOutputError> {
        if self.generation.is_cancelled() {
            return Err(SseOutputError::Unavailable);
        }
        conversions::convert(frame)
    }
}

/// 将运行时的 hook 通知映射为可写入事件账本的输入。
pub fn project_public_event(
    event: &core_runtime_services::runtime_public_events::RuntimePublicEvent,
) -> Result<
    Option<core_contracts::sse_event::EventAppendInput>,
    core_contracts::sse_event::EventAppendError,
> {
    use core_runtime_services::runtime_public_events::RuntimePublicEvent;
    let (event_type, session_id, payload) = match event {
        RuntimePublicEvent::HookExecution(event) => (
            "session.hook_execution",
            event
                .session_id
                .as_ref()
                .map(|s| s.to_string())
                .unwrap_or_default(),
            serde_json::to_value(
                core_wire::events::session::EventSessionHookExecutionProperties {
                    session_id: event.session_id.as_ref().map(|s| s.to_string()),
                    hook_id: event.hook_id.clone(),
                    hook_name: event.hook_name.clone(),
                    hook_event: event.hook_event.clone(),
                    event_type: event.event_type.clone(),
                    output: event.output.clone(),
                    stdout: event.stdout.clone(),
                    stderr: event.stderr.clone(),
                    exit_code: event.exit_code.map(|c| c as f64),
                    outcome: event.outcome.clone(),
                },
            ),
        ),
        RuntimePublicEvent::HookOutput(event) => (
            "session.hook_output",
            event
                .session_id
                .as_ref()
                .map(|s| s.to_string())
                .unwrap_or_default(),
            serde_json::to_value(
                core_wire::events::session::EventSessionHookOutputProperties {
                    session_id: event.session_id.as_ref().map(|s| s.to_string()),
                    source: event.source.clone(),
                    output: event.output.clone(),
                    succeeded: event.succeeded,
                    command: event.command.clone(),
                    blocked: event.blocked,
                },
            ),
        ),
    };
    let payload =
        payload.map_err(|_| core_contracts::sse_event::EventAppendError::InvalidContext)?;
    Ok(Some(core_contracts::sse_event::EventAppendInput::new(
        event_type,
        Some(session_id),
        payload,
    )))
}
