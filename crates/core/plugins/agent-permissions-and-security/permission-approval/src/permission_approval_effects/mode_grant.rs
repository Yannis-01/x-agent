//! Always adapter for a versioned session-mode selection.
use super::{authorize_scope, invalid, scope, version};
use crate::contracts::permission_approval::*;
use codeagent_plugin_permission::contracts::permission::{
    ManageSessionPermissionMode, ModeSelection, PermissionError,
};
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use cordis_plugin_sdk::ServiceRef;
use serde_json::{Value, json};

/// Changes only the session and target mode fixed in the approval plan.
pub struct SessionModeGrantEffect {
    sessions: ServiceRef<SessionPermissionModeService>,
}
impl SessionModeGrantEffect {
    /// Use a Cordis callable session business service.
    pub fn new(sessions: ServiceRef<SessionPermissionModeService>) -> Self {
        Self { sessions }
    }
}
fn mode(plan: &AlwaysAuthorizationPlan) -> Result<String, ApprovalError> {
    let value = plan
        .parameters
        .get("mode_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid)?;
    Ok(value.into())
}
impl ApprovalEffectHandler for SessionModeGrantEffect {
    fn descriptor(&self) -> ApprovalEffectDescriptor {
        ApprovalEffectDescriptor {
            handler_id: "session_mode_grant".into(),
            plan_schema: "session-mode-grant/v1".into(),
        }
    }
    fn validate<'a>(
        &'a self,
        p: &'a AlwaysAuthorizationPlan,
        r: &'a CreateAskRequest,
    ) -> ApprovalFuture<'a, ValidatedEffectPlan> {
        Box::pin(async move {
            if p.handler_id != "session_mode_grant" || p.plan_schema != "session-mode-grant/v1" {
                return Err(invalid());
            }
            authorize_scope(&scope(p)?, r)?;
            version(p)?;
            mode(p)?;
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
                    "cancelled before mode selection".into(),
                ));
            }
            let (scope, revision, mode) = (scope(p)?, version(p)?, mode(p)?);
            let command_key = id.clone();
            let result = self
                .sessions
                .call_async(|service, _| async move {
                    service
                        .set_session_permission_mode(ModeSelection::guarded(
                            scope.session,
                            mode,
                            revision,
                            id,
                        ))
                        .await
                })
                .await;
            Ok(match result {
                Ok(Ok(snapshot)) => EffectApplyOutcome::Applied(
                    json!({"command_key":command_key,"revision":snapshot.revision,"mode_id":snapshot.binding.mode_id}),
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
