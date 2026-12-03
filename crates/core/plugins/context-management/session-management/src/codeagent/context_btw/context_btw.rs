use context_management_contracts::session_management::context::RequestContext;
use context_management_contracts::session_management::context::context_btw::{
    BtwError, BtwReply, ContextBtwApi,
};
use core_contracts::SessionId;

/// 空实现桩：尚未接入的实现返回明确的不可用错误，不 panic。
#[derive(Debug, Default, Clone, Copy)]
pub struct ContextBtw;

impl ContextBtwApi for ContextBtw {
    fn run_side_question(
        &self,
        _session_id: &SessionId,
        _question: &str,
        _request: &RequestContext,
    ) -> Result<BtwReply, BtwError> {
        Err(BtwError::Api(
            "side questions are not implemented".to_string(),
        ))
    }
}
