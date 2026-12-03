use context_management_contracts::session_management::context::RequestContext;
use context_management_contracts::session_management::context::context_adapter::ContextAdapterApi;
use context_management_contracts::session_management::context::context_adapter::{
    AdapterError, OpenAIRequest, OpenAIResponse,
};
use context_management_contracts::session_management::session::Message;

/// 空实现桩：归一化尚未接入，返回明确的不可用错误，不 panic。
#[derive(Debug, Default, Clone, Copy)]
pub struct ContextAdapter;

impl ContextAdapterApi for ContextAdapter {
    fn to_openai(&self, _request_context: &RequestContext) -> Result<OpenAIRequest, AdapterError> {
        Err(AdapterError::Normalize(
            "request normalization is not implemented".to_string(),
        ))
    }

    fn from_openai(&self, _response: &OpenAIResponse) -> Result<Message, AdapterError> {
        Err(AdapterError::InvalidResponse(
            "OpenAI response conversion is not implemented".to_string(),
        ))
    }
}
