//! SDK 事件的 SSE 兼容输出。
mod conversions;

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
