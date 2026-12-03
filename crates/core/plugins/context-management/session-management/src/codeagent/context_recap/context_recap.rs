use context_management_contracts::session_management::context::context_recap::ContextRecapApi;
use context_management_contracts::session_management::context::context_recap::{
    Language, RecapError, RecapTrigger,
};
use context_management_contracts::session_management::session::transcript::OperationId;
use core_contracts::{CancellationToken, SessionId};

/// 空实现桩：尚未接入的实现返回明确的不可用错误，不 panic。
#[derive(Debug, Default, Clone, Copy)]
pub struct ContextRecap;

impl ContextRecapApi for ContextRecap {
    fn generate_recap(
        &self,
        _session_id: &SessionId,
        _trigger: Option<RecapTrigger>,
        _signal: Option<CancellationToken>,
        _op_id: OperationId,
        _language_override: Option<Language>,
        _directory: Option<String>,
    ) -> Result<String, RecapError> {
        Err(RecapError::Api(
            "recap generation is not implemented".to_string(),
        ))
    }
}
