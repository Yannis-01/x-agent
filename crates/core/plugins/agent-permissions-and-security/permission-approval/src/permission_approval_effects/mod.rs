//! Optional business authorization bridges, separate from the approval core.
//! 三种授权处理器只消费既定计划；计划由工具询问处理器在创建审批请求时生成。
#![warn(missing_docs)]
mod mode_grant;
mod rule_grant;
mod settings_rule_grant;
mod settings_rule_writer;
use crate::contracts::permission_approval::*;
use codeagent_plugin_permission::contracts::permission::EvaluationScope;
pub use mode_grant::SessionModeGrantEffect;
pub use rule_grant::RuleGrantEffect;
use serde_json::Value;
pub use settings_rule_grant::{PermissionSettingsWriter, SettingsRuleGrantEffect};

fn invalid() -> ApprovalError {
    ApprovalError::InvalidRequest("invalid frozen authorization plan".into())
}
fn scope(plan: &AlwaysAuthorizationPlan) -> Result<EvaluationScope, ApprovalError> {
    serde_json::from_value(plan.parameters.get("scope").cloned().ok_or_else(invalid)?)
        .map_err(|_| invalid())
}
fn version(plan: &AlwaysAuthorizationPlan) -> Result<u64, ApprovalError> {
    plan.parameters
        .get("expected_revision")
        .and_then(Value::as_u64)
        .ok_or_else(invalid)
}
fn authorize_scope(
    scope: &EvaluationScope,
    request: &CreateAskRequest,
) -> Result<(), ApprovalError> {
    if request.scope.subject != scope.subject
        || request.scope.workspace != scope.workspace
        || request.scope.session.as_deref() != Some(scope.session.as_str())
    {
        return Err(invalid());
    }
    Ok(())
}
