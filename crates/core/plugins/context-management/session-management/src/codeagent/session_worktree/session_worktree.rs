use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::session::session_worktree::SessionWorktreeApi;
use context_management_contracts::session_management::session::session_worktree::{
    WorktreeError, WorktreeExitAction, WorktreeExitResponse, WorktreeSession,
};
use core_contracts::SessionId;

/// 空实现桩：所有契约方法返回默认值或空集合。
#[derive(Debug, Default, Clone, Copy)]
pub struct SessionWorktree;

impl SessionWorktreeApi for SessionWorktree {
    fn create_worktree_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _name: Option<String>,
    ) -> BoxFuture<'a, Result<WorktreeSession, WorktreeError>> {
        Box::pin(async move {
            Err(WorktreeError::Git(
                "worktree sessions are not implemented".to_string(),
            ))
        })
    }

    fn exit_worktree<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _action: WorktreeExitAction,
        _discard_changes: bool,
    ) -> BoxFuture<'a, Result<WorktreeExitResponse, WorktreeError>> {
        Box::pin(async move {
            Err(WorktreeError::Git(
                "worktree exit is not implemented".to_string(),
            ))
        })
    }

    fn cleanup_stale_worktrees(&self) -> BoxFuture<'_, Result<(), WorktreeError>> {
        Box::pin(async move { Ok(()) })
    }

    fn parse_pr_reference(&self, _input: &str) -> Result<Option<u32>, WorktreeError> {
        Ok(None)
    }
}
