use super::*;
use tool_execution_contracts::ToolAskBinding;
use tool_execution_contracts::ToolAskRegistration;

pub(crate) struct AskEntry {
    pub(crate) registration: ToolAskRegistration,
    pub(crate) binding: ToolAskBinding,
}
#[derive(Clone)]
pub(crate) struct AskSnapshot {
    pub(crate) entries: Vec<Arc<AskEntry>>,
}
impl LocalToolRegistry {
    pub(crate) fn register_ask(
        &self,
        binding: ToolAskBinding,
        capacity: usize,
    ) -> Result<ToolAskRegistration, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Register,
                ));
        let result = (|| {
            self.authority.validate_scope(binding.scope())?;
            let mut state = self.state()?;
            if !binding.is_active()
                || state.ask.len() >= capacity
                || state
                    .ask
                    .iter()
                    .any(|entry| entry.binding.same_instance(&binding))
            {
                return Err(ToolRuntimeError::Unavailable);
            }
            let version = state
                .ask_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let registration = ToolAskRegistration::new(binding.scope().clone(), version);
            state.ask.push(Arc::new(AskEntry {
                registration: registration.clone(),
                binding,
            }));
            state.ask_version = version;
            Ok(registration)
        })();
        observation.result(result)
    }
    pub(crate) fn unregister_ask(
        &self,
        registration: &ToolAskRegistration,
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
                .ask
                .iter()
                .position(|entry| &entry.registration == registration)
            else {
                return Ok(false);
            };
            let version = state
                .ask_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let removed = state.ask.remove(index);
            state.ask_version = version;
            drop(state);
            drop(removed);
            Ok(true)
        })();
        if matches!(&result, Ok(false)) {
            observation.outcome(observability_service_contracts::OperationOutcome::NoChange);
        }
        observation.result(result)
    }
    pub(crate) fn ask_snapshot(
        &self,
        access: &ToolAccessPolicy,
    ) -> Result<AskSnapshot, ToolRuntimeError> {
        self.authority.validate_policy(access)?;
        let state = self.state()?;
        let mut entries: Vec<_> = state
            .ask
            .iter()
            .filter(|entry| access.inherits(entry.registration.scope()))
            .cloned()
            .collect();
        entries.sort_by(|a, b| {
            b.binding
                .priority()
                .cmp(&a.binding.priority())
                .then_with(|| {
                    a.registration
                        .generation()
                        .cmp(&b.registration.generation())
                })
        });
        Ok(AskSnapshot { entries })
    }
    pub(super) fn check_ask(
        state: &State,
        access: &ToolAccessPolicy,
        snapshot: &AskSnapshot,
    ) -> Result<(), ToolRuntimeError> {
        let current: Vec<_> = state
            .ask
            .iter()
            .filter(|entry| access.inherits(entry.registration.scope()))
            .collect();
        if current.len() != snapshot.entries.len()
            || snapshot.entries.iter().any(|entry| {
                !entry.binding.is_active() || !current.iter().any(|live| Arc::ptr_eq(live, entry))
            })
        {
            return Err(ToolRuntimeError::Unavailable);
        }
        Ok(())
    }
}
