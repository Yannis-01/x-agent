use super::*;
use tool_execution_contracts::ToolExecutionBinding;
use tool_execution_contracts::ToolExecutionRegistration;

pub(crate) struct ExecutionEntry {
    pub(crate) registration: ToolExecutionRegistration,
    pub(crate) binding: ToolExecutionBinding,
}
#[derive(Clone)]
pub(crate) struct ExecutionSnapshot {
    pub(crate) entries: Vec<Arc<ExecutionEntry>>,
}
impl LocalToolRegistry {
    pub(crate) fn register_execution(
        &self,
        binding: ToolExecutionBinding,
        capacity: usize,
    ) -> Result<ToolExecutionRegistration, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Register,
                ));
        let result = (|| {
            self.authority.validate_scope(binding.scope())?;
            let mut state = self.state()?;
            if !binding.is_active()
                || !(binding.has_around() || binding.has_delegate())
                || state.execution.len() >= capacity
                || state
                    .execution
                    .iter()
                    .any(|entry| entry.binding.same_instance(&binding))
            {
                return Err(ToolRuntimeError::Unavailable);
            }
            let version = state
                .execution_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let registration = ToolExecutionRegistration::new(binding.scope().clone(), version);
            state.execution.push(Arc::new(ExecutionEntry {
                registration: registration.clone(),
                binding,
            }));
            state.execution_version = version;
            Ok(registration)
        })();
        observation.result(result)
    }
    pub(crate) fn unregister_execution(
        &self,
        registration: &ToolExecutionRegistration,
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
                .execution
                .iter()
                .position(|entry| &entry.registration == registration)
            else {
                return Ok(false);
            };
            let version = state
                .execution_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let removed = state.execution.remove(index);
            state.execution_version = version;
            drop(state);
            drop(removed);
            Ok(true)
        })();
        if matches!(&result, Ok(false)) {
            observation.outcome(observability_service_contracts::OperationOutcome::NoChange);
        }
        observation.result(result)
    }
    pub(crate) fn execution_snapshot(
        &self,
        access: &ToolAccessPolicy,
    ) -> Result<ExecutionSnapshot, ToolRuntimeError> {
        self.authority.validate_policy(access)?;
        let state = self.state()?;
        let mut entries: Vec<_> = state
            .execution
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
        Ok(ExecutionSnapshot { entries })
    }
    pub(super) fn check_execution(
        state: &State,
        access: &ToolAccessPolicy,
        snapshot: &ExecutionSnapshot,
    ) -> Result<(), ToolRuntimeError> {
        let current: Vec<_> = state
            .execution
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
