use crate::ServerState;
#[cfg(test)]
use agent_runtime_contracts::ExternalInvocationKind;
pub(super) use codeagent_plugin_agent_runtime::v1::effects::dispatch::*;
#[cfg(test)]
use core_contracts::{ApprovalCapability, ApprovalRisk, Budget};
#[cfg(test)]
use core_contracts::{CallContext, ErrorCategory};
#[cfg(test)]
use std::io;
use tool_execution_contracts::services::EffectEnvironment;
impl EffectEnvironment for ServerState {
    fn effect_ledger(&self) -> Option<&dyn agent_runtime_contracts::EffectLedger> {
        self.effect_ledger()
    }
    fn lock_policy(
        &self,
    ) -> Option<authorization_and_approval_contracts::services::GatewayGuard<'_>> {
        self.lock_policy()
    }
}
#[cfg(test)]
#[path = "../../tests/unit/side_effects/effect/tests.rs"]
mod tests;
