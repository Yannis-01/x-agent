use std::future::ready;

use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactEngine, CompactError,
};
use context_management_contracts::session_management::context::RequestContext;
use context_management_contracts::session_management::session::MessageId;
use core_contracts::SessionId;

/// 摘要引擎空桩。
pub struct CompactLlm;

impl CompactEngine for CompactLlm {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        Box::pin(ready(Err(CompactError::Engine(
            "compact-llm engine is not implemented".to_string(),
        ))))
    }
}
