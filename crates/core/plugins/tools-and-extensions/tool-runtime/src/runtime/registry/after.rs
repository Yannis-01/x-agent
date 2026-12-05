use super::*;
use tool_execution_contracts::ToolAfterBinding;
use tool_execution_contracts::ToolAfterRegistration;

pub(crate) struct AfterEntry {
    pub(crate) registration: ToolAfterRegistration,
    pub(crate) binding: ToolAfterBinding,
}
#[derive(Clone)]
pub(crate) struct AfterSnapshot {
    pub(crate) entries: Vec<Arc<AfterEntry>>,
    pub(crate) required: Vec<ToolPolicyId>,
}
impl LocalToolRegistry {
    pub(crate) fn register_after(
        &self,
        binding: ToolAfterBinding,
    ) -> Result<ToolAfterRegistration, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Register,
                ));
        let result = (|| {
            self.authority.validate_scope(binding.scope())?;
            let mut state = self.state()?;
            if !binding.is_active()
                || state
                    .after
                    .iter()
                    .any(|entry| entry.binding.id() == binding.id())
            {
                return Err(ToolRuntimeError::Unavailable);
            }
            let version = state
                .after_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let registration =
                ToolAfterRegistration::new(binding.id().clone(), binding.scope().clone(), version);
            state.after.push(Arc::new(AfterEntry {
                registration: registration.clone(),
                binding,
            }));
            state.after_version = version;
            Ok(registration)
        })();
        observation.result(result)
    }
    pub(crate) fn unregister_after(
        &self,
        registration: &ToolAfterRegistration,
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
                .after
                .iter()
                .position(|entry| &entry.registration == registration)
            else {
                return Ok(false);
            };
            let version = state
                .after_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let removed = state.after.remove(index);
            state.after_version = version;
            drop(state);
            drop(removed);
            Ok(true)
        })();
        if matches!(&result, Ok(false)) {
            observation.outcome(observability_service_contracts::OperationOutcome::NoChange);
        }
        observation.result(result)
    }
    pub(crate) fn after_snapshot(
        &self,
        access: &ToolAccessPolicy,
        required: &[ToolPolicyId],
    ) -> Result<AfterSnapshot, ToolRuntimeError> {
        self.authority.validate_policy(access)?;
        let state = self.state()?;
        let mut entries: Vec<_> = state
            .after
            .iter()
            .filter(|e| access.inherits(e.registration.scope()))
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
        if required.iter().any(|id| {
            !entries
                .iter()
                .any(|e| e.registration.id() == id && e.binding.is_active())
        }) {
            return Err(ToolRuntimeError::Unavailable);
        }
        Ok(AfterSnapshot {
            entries,
            required: required.to_vec(),
        })
    }
    pub(super) fn check_after(
        state: &State,
        access: &ToolAccessPolicy,
        snapshot: &AfterSnapshot,
    ) -> Result<(), ToolRuntimeError> {
        let current: Vec<_> = state
            .after
            .iter()
            .filter(|e| access.inherits(e.registration.scope()))
            .collect();
        if current.len() != snapshot.entries.len()
            || snapshot
                .entries
                .iter()
                .any(|e| !e.binding.is_active() || !current.iter().any(|live| Arc::ptr_eq(live, e)))
            || snapshot.required.iter().any(|id| {
                !snapshot
                    .entries
                    .iter()
                    .any(|e| e.registration.id() == id && e.binding.is_active())
            })
        {
            return Err(ToolRuntimeError::Unavailable);
        }
        Ok(())
    }
}
