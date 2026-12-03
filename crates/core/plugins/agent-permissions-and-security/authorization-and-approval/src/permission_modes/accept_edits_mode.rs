//! acceptEdits 模式：规则为询问时，工作目录内的写操作放行，其余情况原样返回。
use super::*;
use permission_approval_contracts::permission::*;

/// acceptEdits 模式。
pub struct AcceptEditsMode;
impl PermissionMode for AcceptEditsMode {
    fn descriptor(&self) -> ModeDescriptor {
        builtin_descriptor(ACCEPT_EDITS_MODE_ID)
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
                DecisionVote::Ask if !is_read_only(eval) && is_path_in_working_directory(eval) => {
                    mode_vote(
                        DecisionVote::Allow,
                        "acceptEdits mode allows writes inside the working directory",
                    )
                }
                other => mode_vote(other, "acceptEdits mode keeps the rule result"),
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
