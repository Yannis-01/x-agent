//! SDK 事件的公开投影和 SSE 兼容输出。
mod conversions;
mod runtime_projection;

pub use runtime_projection::project_public_event;
pub(crate) use runtime_projection::{part_delta, part_updated, tool_call_part_updated};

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
