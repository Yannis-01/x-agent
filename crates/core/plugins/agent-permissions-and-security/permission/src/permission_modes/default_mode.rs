//! default 模式：规则为询问时，工作目录内的只读操作放行，其余情况原样返回。
//! 工作目录之外的操作由路径安全检查改写为询问；写操作保持询问。
use super::*;
use crate::contracts::permission::*;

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
            Ok(match eval.rule_outcome {
                DecisionVote::Ask if is_read_only(eval) && is_path_in_working_directory(eval) => {
                    mode_vote(
                        DecisionVote::Allow,
                        "default mode allows read-only operations inside the working directories",
                    )
                }
                other => mode_vote(other, "default mode keeps the rule result"),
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
