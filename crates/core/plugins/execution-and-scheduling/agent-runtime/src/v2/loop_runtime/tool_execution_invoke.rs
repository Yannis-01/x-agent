use super::EngineFactory;
use model_access_contracts::inference::ContentBlock;

impl EngineFactory {
    pub(super) async fn tool_execution(&self, _calls: &[ContentBlock]) {}
}
