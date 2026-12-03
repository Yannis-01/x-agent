use super::LoopEngine;
use model_access_contracts::inference::ContentBlock;

impl LoopEngine {
    pub(super) async fn tool_execution(&self, _calls: &[ContentBlock]) {}
}
