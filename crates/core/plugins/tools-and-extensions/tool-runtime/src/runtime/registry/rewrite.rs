use super::*;
use tool_execution_contracts::ToolInputRewriteBinding;
use tool_execution_contracts::ToolInputRewriteRegistration;

pub(crate) struct RewriteEntry {
    pub(crate) registration: ToolInputRewriteRegistration,
    pub(crate) binding: ToolInputRewriteBinding,
}
impl LocalToolRegistry {
    pub(crate) fn register_rewrite(
        &self,
        binding: ToolInputRewriteBinding,
    ) -> Result<ToolInputRewriteRegistration, ToolRuntimeError> {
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
                    .rewrites
                    .iter()
                    .any(|entry| entry.binding.same_instance(&binding))
            {
                return Err(ToolRuntimeError::Unavailable);
            }
            let version = state
                .rewrite_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let registration = ToolInputRewriteRegistration::new(binding.scope().clone(), version);
            state.rewrites.push(Arc::new(RewriteEntry {
                registration: registration.clone(),
                binding,
            }));
            state.rewrite_version = version;
            Ok(registration)
        })();
        observation.result(result)
    }
    pub(crate) fn unregister_rewrite(
        &self,
        registration: &ToolInputRewriteRegistration,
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
                .rewrites
                .iter()
                .position(|entry| &entry.registration == registration)
            else {
                return Ok(false);
            };
            let version = state
                .rewrite_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let removed = state.rewrites.remove(index);
            state.rewrite_version = version;
            drop(state);
            drop(removed);
            Ok(true)
        })();
        if matches!(&result, Ok(false)) {
            observation.outcome(observability_service_contracts::OperationOutcome::NoChange);
        }
        observation.result(result)
    }
    pub(crate) fn rewrite_snapshot(
        &self,
        access: &ToolAccessPolicy,
        required: &[ToolInputRewriteRegistration],
    ) -> Result<Vec<Arc<RewriteEntry>>, ToolRuntimeError> {
        self.authority.validate_policy(access)?;
        let state = self.state()?;
        let mut entries: Vec<_> = state
            .rewrites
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
        for receipt in required {
            if !entries
                .iter()
                .any(|entry| &entry.registration == receipt && entry.binding.is_active())
            {
                return Err(ToolRuntimeError::Unavailable);
            }
        }
        Ok(entries)
    }
    pub(crate) fn check_required_rewrites(
        &self,
        access: &ToolAccessPolicy,
        required: &[ToolInputRewriteRegistration],
        applied: &[ToolInputRewriteRegistration],
    ) -> Result<(), ToolRuntimeError> {
        if required.is_empty() {
            return Ok(());
        }
        let state = self.state()?;
        Self::check_required_rewrites_in(&state, access, required, applied)
    }
    pub(super) fn check_required_rewrites_in(
        state: &State,
        access: &ToolAccessPolicy,
        required: &[ToolInputRewriteRegistration],
        applied: &[ToolInputRewriteRegistration],
    ) -> Result<(), ToolRuntimeError> {
        for receipt in required {
            if !applied.contains(receipt)
                || !state.rewrites.iter().any(|entry| {
                    &entry.registration == receipt
                        && entry.binding.is_active()
                        && access.inherits(entry.registration.scope())
                })
            {
                return Err(ToolRuntimeError::Unavailable);
            }
        }
        Ok(())
    }
}
