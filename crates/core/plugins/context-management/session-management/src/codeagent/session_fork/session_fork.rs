use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::session::session_fork::ForkError;
use context_management_contracts::session_management::session::session_fork::SessionForkApi;
use context_management_contracts::session_management::session::{MessageAnchor, SessionResponse};
use core_contracts::SessionId;

/// 空实现桩：所有契约方法返回默认值或空集合。
#[derive(Debug, Default, Clone, Copy)]
pub struct SessionFork;

impl SessionForkApi for SessionFork {
    fn fork_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _at_anchor: Option<MessageAnchor>,
        _custom_title: Option<String>,
        _full: Option<bool>,
    ) -> BoxFuture<'a, Result<SessionId, ForkError>> {
        Box::pin(async move {
            Err(ForkError::Persistence(
                "session forking is not implemented".to_string(),
            ))
        })
    }

    fn list_children<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
}
