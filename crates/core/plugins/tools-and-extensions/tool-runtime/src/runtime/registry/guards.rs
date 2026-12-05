//! Exact-target guard ownership, separate from before policy and schema views.
use super::*;
use core_contracts::CancellationToken;
use tool_execution_contracts::ToolGuardBinding;
use tool_execution_contracts::ToolGuardRegistration;

pub(crate) struct GuardEntry {
    pub(crate) registration: ToolGuardRegistration,
    pub(crate) binding: ToolGuardBinding,
    revoked: CancellationToken,
}

#[cfg(test)]
#[path = "../../../tests/unit/runtime/registry/guards.rs"]
mod tests;
impl GuardEntry {
    pub(crate) fn is_active(&self) -> bool {
        !self.revoked.is_cancelled() && self.binding.is_active()
    }
    pub(crate) fn is_ready(&self) -> bool {
        self.is_active() && self.binding.is_ready()
    }
}
pub(crate) struct GuardSnapshot {
    pub(crate) entries: Vec<std::sync::Weak<GuardEntry>>,
}
impl LocalToolRegistry {
    pub(crate) fn register_guard(
        &self,
        binding: ToolGuardBinding,
    ) -> Result<ToolGuardRegistration, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Register,
                ));
        let result = (|| {
            self.authority.validate_scope(binding.target().scope())?;
            let mut state = self.state()?;
            if !binding.is_active() {
                return Err(ToolRuntimeError::Unavailable);
            }
            if !state
                .entries
                .iter()
                .any(|entry| &entry.registration == binding.target())
            {
                return Err(ToolRuntimeError::StaleRegistration {
                    name: binding.target().name().clone(),
                });
            }
            let generation = state
                .guard_generation
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let registration = ToolGuardRegistration::new(binding.target(), generation);
            state.guards.push(Arc::new(GuardEntry {
                registration: registration.clone(),
                binding,
                revoked: CancellationToken::new(),
            }));
            state.guard_generation = generation;
            Ok(registration)
        })();
        observation.result(result)
    }
    pub(crate) fn unregister_guard(
        &self,
        registration: &ToolGuardRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Unregister,
                ));
        let result = (|| {
            self.authority.validate_scope(registration.scope())?;
            let mut state = self.state()?;
            let Some(index) = state
                .guards
                .iter()
                .position(|guard| &guard.registration == registration)
            else {
                return Ok(false);
            };
            let removed = state.guards.remove(index);
            removed.revoked.cancel();
            drop(state);
            drop(removed);
            Ok(true)
        })();
        if matches!(result, Ok(false)) {
            observation.outcome(observability_service_contracts::OperationOutcome::NoChange);
        }
        observation.result(result)
    }
    pub(crate) fn guards_snapshot(
        &self,
        target: &ToolRegistration,
    ) -> Result<GuardSnapshot, ToolRuntimeError> {
        let state = self.state()?;
        let entries = state
            .guards
            .iter()
            .filter(|guard| guard.registration.target() == &target.reference())
            .map(Arc::downgrade)
            .collect();
        Ok(GuardSnapshot { entries })
    }
    pub(super) fn check_guards(
        state: &State,
        target: &ToolRegistration,
        snapshot: &GuardSnapshot,
    ) -> Result<(), ToolRuntimeError> {
        let current: Vec<_> = state
            .guards
            .iter()
            .filter(|guard| guard.registration.target() == &target.reference())
            .collect();
        if current.len() != snapshot.entries.len()
            || snapshot.entries.iter().any(|guard| {
                !current.iter().any(|live| {
                    live.is_active() && std::sync::Weak::ptr_eq(guard, &Arc::downgrade(live))
                })
            })
        {
            return Err(ToolRuntimeError::Unavailable);
        }
        Ok(())
    }
    pub(super) fn remove_guards(
        state: &mut State,
        target: Option<&ToolRegistration>,
    ) -> Vec<Arc<GuardEntry>> {
        let mut removed = Vec::new();
        let mut index = 0;
        while index < state.guards.len() {
            if target.is_none_or(|target| {
                state.guards[index].registration.target() == &target.reference()
            }) {
                let guard = state.guards.remove(index);
                guard.revoked.cancel();
                removed.push(guard);
            } else {
                index += 1;
            }
        }
        removed
    }
}
