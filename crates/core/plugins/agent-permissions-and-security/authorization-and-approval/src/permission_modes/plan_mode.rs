//! plan 模式：规则允许或拒绝时原样返回；规则为询问时，只读操作放行，写操作拒绝。
use super::*;
use permission_approval_contracts::permission::*;

/// plan 模式。
pub struct PlanMode;
impl PermissionMode for PlanMode {
    fn descriptor(&self) -> ModeDescriptor {
        builtin_descriptor(PLAN_MODE_ID)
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
                DecisionVote::Ask if is_read_only(eval) => {
                    mode_vote(DecisionVote::Allow, "plan mode allows read-only operations")
                }
                DecisionVote::Ask => {
                    mode_vote(DecisionVote::Deny, "plan mode denies write operations")
                }
                other => mode_vote(other, "plan mode keeps the rule result"),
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
