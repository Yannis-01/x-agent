use super::*;
use serde_json::Value;
use std::sync::Arc;

/// Business identity and state format of a mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeDescriptor {
    /// Stable business name.
    pub mode_id: String,
    /// Format understood by this implementation.
    pub state_schema: String,
}

/// Pure state-transition context.
#[derive(Clone, Debug)]
pub struct ModeTransition {
    /// Session scope.
    pub scope: EvaluationScope,
    /// Prior mode, if any.
    pub previous_mode: Option<String>,
    /// Whether the prior implementation can be called.
    pub previous_available: bool,
    /// Target mode.
    pub target_mode: String,
}

/// Independently supplied permission strategy.
pub trait PermissionMode: Send + Sync {
    /// Business descriptor.
    fn descriptor(&self) -> ModeDescriptor;
    /// Availability in a particular session.
    fn is_available<'a>(&'a self, session: &'a SessionSnapshot) -> PermissionFuture<'a, bool>;
    /// 根据规则判断结果、本次调用的输入和路径判断能力做出模式的决策（结果 B）。
    fn evaluate_permission_mode<'a>(
        &'a self,
        eval: &'a Evaluation,
    ) -> PermissionFuture<'a, VoteWithReason>;
    /// Compute target state without irreversible side effects.
    fn on_enter<'a>(
        &'a self,
        transition: &'a ModeTransition,
        state: Value,
    ) -> PermissionFuture<'a, Value>;
    /// Compute exit state without irreversible side effects.
    fn on_exit<'a>(
        &'a self,
        transition: &'a ModeTransition,
        state: Value,
    ) -> PermissionFuture<'a, Value>;
}

/// Business query view over Cordis-provided modes.
pub trait GetPermissionMode: Send + Sync {
    /// Current available mode descriptors.
    fn get_permission_modes(&self) -> PermissionFuture<'_, Vec<ModeDescriptor>>;
    /// Find a callable mode by its business name.
    fn get_permission_mode<'a>(
        &'a self,
        id: &'a str,
    ) -> PermissionFuture<'a, Arc<dyn PermissionMode>>;
}
