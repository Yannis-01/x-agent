use crate::ServerState;
pub(super) use codeagent_plugin_agent_runtime_v2::v1::effects::dispatch::*;
#[cfg(test)]
use core_contracts::{ApprovalCapability, ApprovalRisk, Budget};
#[cfg(test)]
use core_contracts::{CallContext, ErrorCategory, ExternalInvocationKind};
use core_services::base::EffectEnvironment;
#[cfg(test)]
use std::io;
impl EffectEnvironment for ServerState {
    fn effect_ledger(&self) -> Option<&dyn core_contracts::EffectLedger> {
        self.effect_ledger()
    }
    fn lock_policy(&self) -> Option<core_services::base::GatewayGuard<'_>> {
        self.lock_policy()
    }
}
#[cfg(test)]
#[path = "../../tests/unit/side_effects/effect/tests.rs"]
mod tests;
