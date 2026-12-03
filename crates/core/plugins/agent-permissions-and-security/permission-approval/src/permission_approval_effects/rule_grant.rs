//! Always adapter for a versioned idempotent rule grant.
use super::{authorize_scope, invalid, scope, version};
use crate::contracts::permission_approval::*;
use codeagent_plugin_permission::contracts::permission::{DecisionVote, PermissionError};
use codeagent_plugin_permission::contracts::permission_rules::*;
use codeagent_plugin_permission::contracts::services::permission_rules::RuleManagementService;
use cordis_plugin_sdk::ServiceRef;

/// Applies only the rules fixed in the original approval plan.
// TODO(规则归属)：按设计，“始终允许”增加的规则属于工作区；这里目前按会话作用域写入内存规则，
// 会话工作目录的查询方法由会话模块提供后，改为写入对应工作目录的工作区级规则。
pub struct RuleGrantEffect {
    rules: ServiceRef<RuleManagementService>,
}
impl RuleGrantEffect {
    /// Use a Cordis callable business service.
    pub fn new(rules: ServiceRef<RuleManagementService>) -> Self {
        Self { rules }
    }
}
fn rules(plan: &AlwaysAuthorizationPlan) -> Result<Vec<RuleSpec>, ApprovalError> {
    let rules: Vec<RuleSpec> =
        serde_json::from_value(plan.parameters.get("rules").cloned().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
    if rules.is_empty() || rules.iter().any(|r| r.behavior != DecisionVote::Allow) {
        return Err(invalid());
    }
    Ok(rules)
}
impl ApprovalEffectHandler for RuleGrantEffect {
    fn descriptor(&self) -> ApprovalEffectDescriptor {
        ApprovalEffectDescriptor {
            handler_id: "rule_grant".into(),
            plan_schema: "rule-grant/v1".into(),
        }
    }
    fn validate<'a>(
        &'a self,
        p: &'a AlwaysAuthorizationPlan,
        r: &'a CreateAskRequest,
    ) -> ApprovalFuture<'a, ValidatedEffectPlan> {
        Box::pin(async move {
            if p.handler_id != "rule_grant" || p.plan_schema != "rule-grant/v1" {
                return Err(invalid());
            }
            authorize_scope(&scope(p)?, r)?;
            version(p)?;
            rules(p)?;
            Ok(p.clone())
        })
    }
    fn apply<'a>(
        &'a self,
        id: String,
        p: &'a ValidatedEffectPlan,
        signal: EffectSignal,
    ) -> ApprovalFuture<'a, EffectApplyOutcome> {
        Box::pin(async move {
            if signal.is_cancelled() {
                return Ok(EffectApplyOutcome::NotApplied(
                    "cancelled before grant".into(),
                ));
            }
            let (scope, revision, rules) = (scope(p)?, version(p)?, rules(p)?);
            let result = self
                .rules
                .call_async(|service, _| async move {
                    service
                        .grant_permission_rules(scope, id, revision, rules)
                        .await
                })
                .await;
            Ok(match result {
                Ok(Ok(receipt)) => EffectApplyOutcome::Applied(
                    serde_json::to_value(receipt).map_err(|_| invalid())?,
                ),
                Ok(Err(PermissionError::StoreFailure(reason))) => {
                    EffectApplyOutcome::OutcomeUnknown(reason)
                }
                Ok(Err(error)) => EffectApplyOutcome::NotApplied(error.to_string()),
                Err(error) => EffectApplyOutcome::NotApplied(error.to_string()),
            })
        })
    }
}
