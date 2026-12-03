//! Business plan compatibility; capability lifecycle belongs to Cordis.
use permission_approval_contracts::permission_approval::*;

/// Check a frozen plan without changing its authorization parameters.
pub(crate) fn check_permission_approval_plan(
    handler: &dyn ApprovalEffectHandler,
    plan: &AlwaysAuthorizationPlan,
) -> bool {
    let descriptor = handler.descriptor();
    descriptor.handler_id == plan.handler_id && descriptor.plan_schema == plan.plan_schema
}
