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

        /// 用手写的对外名与载荷构造（无 core_wire 契约类型的事件用）。
        pub(super) fn from_parts(sdk_type: impl Into<String>, properties: Value) -> Self {
            Self {
                sdk_type: sdk_type.into(),
                properties,
            }
        }

        pub(super) fn into_parts(self) -> (String, Value) {
            (self.sdk_type, self.properties)
        }
    }
}

mod conversions;

pub use conversions::adapt_public_event;
pub use conversions::project_public_event;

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
