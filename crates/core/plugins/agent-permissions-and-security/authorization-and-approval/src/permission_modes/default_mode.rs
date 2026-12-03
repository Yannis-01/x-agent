//! default 模式：原样返回规则判断结果。
use super::*;
use permission_approval_contracts::permission::*;

/// default 模式。
pub struct DefaultMode;
impl PermissionMode for DefaultMode {
    fn descriptor(&self) -> ModeDescriptor {
        builtin_descriptor(DEFAULT_MODE_ID)
    }
    fn is_available<'a>(&'a self, session: &'a SessionSnapshot) -> PermissionFuture<'a, bool> {
        always_available(session)
    }
    fn evaluate_permission_mode<'a>(
        &'a self,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            Ok(mode_vote(
                eval.rule_outcome,
                "default mode keeps the rule result",
            ))
        })
    }
    fn on_enter<'a>(
        &'a self,
        transition: &'a ModeTransition,
        state: Value,
    ) -> PermissionFuture<'a, Value> {
        keep_state(transition, state)
    }
    fn on_exit<'a>(
        &'a self,
        transition: &'a ModeTransition,
        state: Value,
    ) -> PermissionFuture<'a, Value> {
        keep_state(transition, state)
    }
}
