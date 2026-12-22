//! 模型编解码库和传输共享的协议辅助逻辑及兼容类型。
mod body_debug;
mod error;
pub mod gateway_address;
mod managed_provider;
pub mod observation;
pub mod openai;
pub mod reasoning_history;
mod retry_budget;
pub use retry_budget::RetryBudget;
mod scope;
pub mod sse;
pub mod tools;
mod wire;

pub use body_debug::RequestBodyDebug;
pub use error::*;
pub use managed_provider::managed_model_provider;
pub use scope::scope_adapter_identity;
pub use wire::*;

pub const CONTEXT_ATTACHMENT_BLOCK: &str = "context.attachment";

/// Extract the model-facing text of a legacy context attachment.
pub fn context_attachment_text(payload: &serde_json::Value) -> Option<&str> {
    payload
        .get("content")?
        .as_str()
        .filter(|text| !text.is_empty())
}
