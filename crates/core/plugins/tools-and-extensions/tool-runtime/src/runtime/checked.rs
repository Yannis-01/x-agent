//! Tool Runtime authority checks at the Core provider boundary.
use std::sync::Arc;
use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolAfterBinding, ToolAskBinding, ToolAuthorityVerifier,
    ToolBeforeBinding, ToolCall, ToolCallContext, ToolCatalog, ToolDefinition,
    ToolExecutionBinding, ToolExecutionMode, ToolGateway, ToolGuardBinding, ToolInfo,
    ToolInputRewriteBinding, ToolInvocationResult, ToolName, ToolPreparation,
    ToolPreparationFuture, ToolPreparedCall, ToolRegistration, ToolRegistrationOptions,
    ToolRuntimeBackend, ToolRuntimeError, ToolRuntimeFuture, ToolSchemaQuery, ToolSchemaSnapshot,
};

#[derive(Clone)]
pub(crate) struct CheckedToolRuntime {
    authority: ToolAuthorityVerifier,
    backend: Arc<dyn ToolRuntimeBackend>,
    recorder: observability_service_contracts::OperationRecorder,
    policies: Arc<super::agent_policy::AgentPolicyRegistry>,
}

impl ToolRuntimeBackend for CheckedToolRuntime {
    /// Wait for work admitted to this exact registration to release its actual
    /// Runtime permits. Unregister first to close new admission. This neither
    /// cancels that work nor drains another registration with the same name.
    /// The issuing Host remains responsible after timeout or caller wait drop.
    fn drain_registration<'a>(
        &'a self,
        registration: &'a ToolRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async move {
            self.precheck(
                observability_service_contracts::OperationKind::Drain,
                self.authority
                    .validate_scope(registration.scope())
                    .map_err(ToolRuntimeError::from),
            )?;
            self.backend.drain_registration(registration).await
        })
    }
    /// Attach a deny-only callback to the exact registered target. Its real
    /// owner must still be active; this never grants execution permission.
    fn register_guard(
        &self,
        binding: ToolGuardBinding,
    ) -> Result<tool_execution_contracts::ToolGuardRegistration, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ),
            (|| {
                self.authority.validate_scope(binding.target().scope())?;
                if !binding.is_active() {
                    return Err(ToolRuntimeError::Unavailable);
                }
                Ok(())
            })(),
        )?;
        self.backend.register_guard(binding)
    }
    /// Revoke only this guard instance. This is neither target unregistration
    /// nor a receipt that an already-admitted tool body has drained.
    fn unregister_guard(
        &self,
        registration: &tool_execution_contracts::ToolGuardRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Unregister,
            ),
            self.authority
                .validate_scope(registration.scope())
                .map_err(ToolRuntimeError::from),
        )?;
        self.backend.unregister_guard(registration)
    }
    fn register_after(
        &self,
        binding: ToolAfterBinding,
    ) -> Result<tool_execution_contracts::ToolAfterRegistration, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ),
            (|| {
                self.authority.validate_scope(binding.scope())?;
                if !binding.is_active() {
                    return Err(ToolRuntimeError::Unavailable);
                }

                Ok(())
            })(),
        )?;
        self.backend.register_after(binding)
    }
    fn unregister_after(
        &self,
        registration: &tool_execution_contracts::ToolAfterRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Unregister,
            ),
            (|| {
                self.authority.validate_scope(registration.scope())?;

                Ok(())
            })(),
        )?;
        self.backend.unregister_after(registration)
    }
    /// Observe this exact producer's real effects, even after Runtime withdrawal.
    fn drain_after<'a>(
        &'a self,
        registration: &'a tool_execution_contracts::ToolAfterRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async move {
            self.precheck(
                observability_service_contracts::OperationKind::Drain,
                self.authority
                    .validate_scope(registration.scope())
                    .map_err(ToolRuntimeError::from),
            )?;
            self.backend.drain_after(registration).await
        })
    }
    fn register_rewrite(
        &self,
        binding: ToolInputRewriteBinding,
    ) -> Result<tool_execution_contracts::ToolInputRewriteRegistration, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ),
            (|| {
                self.authority.validate_scope(binding.scope())?;
                if !binding.is_active() {
                    return Err(ToolRuntimeError::Unavailable);
                }

                Ok(())
            })(),
        )?;
        self.backend.register_rewrite(binding)
    }
    fn unregister_rewrite(
        &self,
        registration: &tool_execution_contracts::ToolInputRewriteRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Unregister,
            ),
            (|| {
                self.authority.validate_scope(registration.scope())?;

                Ok(())
            })(),
        )?;
        self.backend.unregister_rewrite(registration)
    }
    fn register_execution(
        &self,
        binding: ToolExecutionBinding,
    ) -> Result<tool_execution_contracts::ToolExecutionRegistration, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ),
            (|| {
                self.authority.validate_scope(binding.scope())?;
                if !binding.is_active() || !(binding.has_around() || binding.has_delegate()) {
                    return Err(ToolRuntimeError::Unavailable);
                }

                Ok(())
            })(),
        )?;
        self.backend.register_execution(binding)
    }
    fn unregister_execution(
        &self,
        registration: &tool_execution_contracts::ToolExecutionRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Unregister,
            ),
            (|| {
                self.authority.validate_scope(registration.scope())?;

                Ok(())
            })(),
        )?;
        self.backend.unregister_execution(registration)
    }
    /// Observe actual work owned by this exact registration, including after
    /// its Runtime generation closed. This neither admits nor cancels work.
    /// Lifecycle cleanup closes the SDK owner before unregistering and draining.
    /// Unregister alone does not revoke an admitted snapshot; observing an
    /// active owner is not a promise that it cannot start later work.
    fn drain_execution<'a>(
        &'a self,
        registration: &'a tool_execution_contracts::ToolExecutionRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async move {
            self.precheck(
                observability_service_contracts::OperationKind::Drain,
                self.authority
                    .validate_scope(registration.scope())
                    .map_err(ToolRuntimeError::from),
            )?;
            self.backend.drain_execution(registration).await
        })
    }
    fn register_ask(
        &self,
        binding: ToolAskBinding,
    ) -> Result<tool_execution_contracts::ToolAskRegistration, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ),
            (|| {
                self.authority.validate_scope(binding.scope())?;
                if !binding.is_active() {
                    return Err(ToolRuntimeError::Unavailable);
                }

                Ok(())
            })(),
        )?;
        self.backend.register_ask(binding)
    }
    fn unregister_ask(
        &self,
        registration: &tool_execution_contracts::ToolAskRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Unregister,
            ),
            (|| {
                self.authority.validate_scope(registration.scope())?;

                Ok(())
            })(),
        )?;
        self.backend.unregister_ask(registration)
    }
    fn register_before(
        &self,
        binding: ToolBeforeBinding,
    ) -> Result<tool_execution_contracts::ToolBeforeRegistration, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ),
            (|| {
                self.authority.validate_scope(binding.scope())?;
                if !binding.is_active() {
                    return Err(ToolRuntimeError::Unavailable);
                }

                Ok(())
            })(),
        )?;
        self.backend.register_before(binding)
    }
    fn unregister_before(
        &self,
        registration: &tool_execution_contracts::ToolBeforeRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Unregister,
            ),
            (|| {
                self.authority.validate_scope(registration.scope())?;

                Ok(())
            })(),
        )?;
        self.backend.unregister_before(registration)
    }
}

impl CheckedToolRuntime {
    /// Share the actual backend Host's formal writer. Only refusals proven to
    /// precede backend delegation are emitted here; successful paths are not
    /// recorded twice. Query publication/export does not own this writer.
    pub(crate) fn new(
        authority: ToolAuthorityVerifier,
        backend: Arc<dyn ToolRuntimeBackend>,
        recorder: observability_service_contracts::OperationRecorder,
        policies: Arc<super::agent_policy::AgentPolicyRegistry>,
    ) -> Self {
        Self {
            authority,
            backend,
            recorder,
            policies,
        }
    }
    /// Resolve a deferred policy from the per-instance table before any check.
    /// A call that defers but matches no registered instance is denied, not
    /// failed: the Agent Runtime publishes the policy before the Loop starts.
    fn resolve_context(
        &self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> Result<ToolCallContext, ToolRuntimeError> {
        if context.resolved().is_some() {
            return Ok(context);
        }
        let request = context.request();
        match self.policies.resolve(
            request
                .session_id
                .as_ref()
                .ok_or(ToolRuntimeError::InvalidInput {
                    name: call.name.clone(),
                    detail: "a session is required to resolve a deferred tool policy".to_owned(),
                })?,
            request.agent_instance_id.as_deref(),
        ) {
            Some(access) => Ok(context.with_access(access)),
            None => Err(ToolRuntimeError::NotVisible {
                name: call.name.clone(),
            }),
        }
    }
    /// Only a rejection proven to occur before backend delegation is recorded
    /// here. Successful/backend-entered paths belong to their actual producer.
    fn precheck<T>(
        &self,
        kind: observability_service_contracts::OperationKind,
        result: Result<T, ToolRuntimeError>,
    ) -> Result<T, ToolRuntimeError> {
        use observability_service_contracts::{
            OperationCompletion, OperationExecutionState, OperationKind, OperationRootReason,
            OperationStart,
        };
        use std::panic::{AssertUnwindSafe, catch_unwind};
        if let Err(error) = &result {
            let completion = OperationCompletion {
                outcome: super::diagnostics::error_outcome(error),
                execution: (kind == OperationKind::ToolCall)
                    .then_some(OperationExecutionState::NotStarted),
            };
            let start = OperationStart::Root {
                reason: if kind == OperationKind::ToolCall {
                    OperationRootReason::MissingParentContext
                } else {
                    OperationRootReason::RuntimeLifecycle
                },
                link: None,
            };
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if let Ok(token) = self.recorder.begin(kind, start) {
                    token.end(completion);
                }
            }));
        }
        result
    }
    fn checked_access<'a>(
        &self,
        context: &'a ToolCallContext,
    ) -> Result<&'a ToolAccessPolicy, ToolRuntimeError> {
        // This provider has no trusted resolver for deferred policies yet.
        let access = context.resolved().ok_or(ToolRuntimeError::Unavailable)?;
        self.authority.validate_policy(access)?;
        Ok(access)
    }

    fn checked_info(
        &self,
        name: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Query(
                observability_service_contracts::QueryOperation::Lookup,
            ),
            (|| {
                self.authority.validate_policy(access)?;
                if !access.permits_name(name) {
                    return Err(ToolRuntimeError::NotVisible { name: name.clone() });
                }
                Ok(())
            })(),
        )?;
        let Some(info) = self.backend.lookup(name, access)? else {
            return Ok(None);
        };
        if &info.schema.name != name && !info.aliases.contains(name) {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "lookup returned another tool's metadata".into(),
            });
        }
        self.authority
            .validate_capabilities(&info.required_capabilities)?;
        self.authority.validate_scope(&info.scope)?;
        if !info.permits_requested(name, access) {
            return Err(ToolRuntimeError::NotVisible { name: name.clone() });
        }
        Ok(Some(info))
    }
    fn check_call(
        &self,
        name: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<(), ToolRuntimeError> {
        self.checked_info(name, access)?
            .ok_or_else(|| ToolRuntimeError::NotFound { name: name.clone() })?;
        Ok(())
    }
}

/// The backend owns the single registration state. It must also validate the
/// policy and exact binding atomically at execution admission; this wrapper's
/// metadata precheck is not a registration lease or an in-flight drain receipt.
impl ToolCatalog for CheckedToolRuntime {
    fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ),
            (|| {
                self.authority.validate_scope(scope)?;
                self.authority
                    .validate_capabilities(&definition.required_capabilities)?;
                for required in definition.required_rewrites() {
                    self.authority.validate_scope(required.scope())?;
                }

                Ok(())
            })(),
        )?;
        self.backend.register(scope, definition, options)
    }
    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Unregister,
            ),
            (|| {
                self.authority.validate_scope(registration.scope())?;

                Ok(())
            })(),
        )?;
        self.backend.unregister(registration)
    }
    fn schemas(&self, query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Query(
                observability_service_contracts::QueryOperation::Schemas,
            ),
            (|| {
                self.authority.validate_policy(&query.access)?;

                Ok(())
            })(),
        )?;
        let snapshot = self.backend.schemas(query)?;
        // Validate the same frozen presentation rows, rather than looking up
        // names again and accidentally mixing registration generations.
        for info in snapshot.infos() {
            self.authority.validate_scope(&info.scope)?;
            self.authority
                .validate_capabilities(&info.required_capabilities)?;
        }
        Ok(super::schema_projection::refilter(snapshot, query))
    }
    fn lookup(
        &self,
        name: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        self.checked_info(name, access)
    }
}
impl ToolGateway for CheckedToolRuntime {
    fn prepare<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> ToolPreparationFuture<'a> {
        let context = match self.resolve_context(call.clone(), context) {
            Ok(context) => context,
            Err(error) => return Box::pin(async move { Err(error) }),
        };
        if let Err(error) = self.precheck(
            observability_service_contracts::OperationKind::ToolCall,
            self.checked_access(&context).map(|_| ()),
        ) {
            return Box::pin(async move { Err(error) });
        }
        if let Err(error) = self.check_call(&call.name, context.access()) {
            return Box::pin(async move {
                self.backend
                    .reject(call, context, error)
                    .await
                    .map(ToolPreparation::Finished)
            });
        }
        self.backend.prepare(call, context)
    }
    fn execution_mode(
        &self,
        prepared: &ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        self.precheck(
            observability_service_contracts::OperationKind::Query(
                observability_service_contracts::QueryOperation::Mode,
            ),
            self.checked_access(prepared.data().context()).map(|_| ()),
        )?;
        self.backend.execution_mode(prepared)
    }
    fn invoke<'a>(
        &'a self,
        prepared: ToolPreparedCall,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        if let Err(error) = self.precheck(
            observability_service_contracts::OperationKind::ToolCall,
            self.checked_access(prepared.data().context()).map(|_| ()),
        ) {
            return Box::pin(async move { Err(error) });
        }
        // Only the issuing backend can claim the opaque prepared binding.
        // Another by-name precheck could settle another call while leaving the
        // original prepared owner pending; it is not an admission lease.
        self.backend.invoke(prepared)
    }
    fn reject<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
        error: ToolRuntimeError,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        if let Err(error) = self.precheck(
            observability_service_contracts::OperationKind::ToolCall,
            self.checked_access(&context).map(|_| ()),
        ) {
            return Box::pin(async move { Err(error) });
        }
        self.backend.reject(call, context, error)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/checked.rs"]
mod tests;
