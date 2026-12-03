//! dontAsk 模式：规则为询问时直接拒绝，不弹出确认。
use super::*;
use permission_approval_contracts::permission::*;

/// dontAsk 模式。
pub struct DontAskMode;
impl PermissionMode for DontAskMode {
    fn descriptor(&self) -> ModeDescriptor {
        builtin_descriptor(DONT_ASK_MODE_ID)
    }
    fn is_available<'a>(&'a self, session: &'a SessionSnapshot) -> PermissionFuture<'a, bool> {
        always_available(session)
    }
    fn evaluate_permission_mode<'a>(
        &'a self,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, VoteWithReason> {
        Box::pin(async move {
            Ok(match eval.rule_outcome {
                DecisionVote::Ask => mode_vote(DecisionVote::Deny, "dontAsk mode denies asks"),
                other => mode_vote(other, "dontAsk mode keeps the rule result"),
            })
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
