use crate::ServerState;
#[cfg(test)]
use agent_contracts::{ApprovalCapability, ApprovalRisk, Budget};
#[cfg(test)]
use agent_contracts::{CallContext, ErrorCategory, ExternalInvocationKind};
pub(super) use agent_effects::dispatch::*;
use agent_service_contracts::EffectEnvironment;
#[cfg(test)]
use std::io;
impl EffectEnvironment for ServerState {
    fn effect_ledger(&self) -> Option<&dyn agent_contracts::EffectLedger> {
        self.effect_ledger()
    }
    fn lock_policy(&self) -> Option<agent_service_contracts::GatewayGuard<'_>> {
        self.lock_policy()
    }
}
#[cfg(test)]
#[path = "../../tests/unit/side_effects/effect/tests.rs"]
mod tests;
