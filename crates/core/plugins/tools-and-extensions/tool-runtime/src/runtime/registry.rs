use super::schema::InputSchema;
mod after;
pub(super) use after::{AfterEntry, AfterSnapshot};
mod ask;
pub(super) use ask::{AskEntry, AskSnapshot};
mod discovery;
mod execution;
pub use discovery::{DiscoveryError, DiscoveryReceipt, ToolPresentation};
mod guards;
pub(super) use guards::{GuardEntry, GuardSnapshot};
mod names;
mod query;
mod rewrite;
pub(super) use execution::ExecutionEntry;
pub(super) use rewrite::RewriteEntry;
#[cfg(test)]
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard};
use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolAuthorityVerifier, ToolBeforeRegistration, ToolCatalog,
    ToolConflictPolicy, ToolDefinition, ToolInfo, ToolName, ToolPolicyId, ToolRegistration,
    ToolRegistrationOptions, ToolRuntimeError, ToolSchemaQuery, ToolSchemaSnapshot,
};
use tool_execution_contracts::{ToolBeforeBinding, ToolRegistryChangedNotice};
use tool_execution_contracts::{ToolRegistryViewChange, ToolRegistryViewReference};

pub(super) struct Entry {
    pub(super) registration: ToolRegistration,
    pub(super) definition: Arc<ToolDefinition>,
    pub(super) schema: Option<InputSchema>,
    options: ToolRegistrationOptions,
}
impl Entry {
    fn info(&self, aliases: Vec<ToolName>) -> ToolInfo {
        self.definition
            .info(&self.registration, &self.options, aliases)
    }
}

#[derive(Default)]
struct State {
    entries: Vec<Arc<Entry>>,
    presentations: Vec<(ToolRegistration, ToolPresentation)>,
    discovery: std::collections::BTreeMap<core_contracts::SessionId, discovery::SessionDiscovery>,
    version: u64,
    registration_generation: u64,
    retired: bool,
    before_version: u64,
    before: Vec<Arc<BeforeEntry>>,
    ask_version: u64,
    ask: Vec<Arc<AskEntry>>,
    execution_version: u64,
    execution: Vec<Arc<ExecutionEntry>>,
    rewrite_version: u64,
    rewrites: Vec<Arc<RewriteEntry>>,
    after_version: u64,
    after: Vec<Arc<AfterEntry>>,
    guard_generation: u64,
    guards: Vec<Arc<GuardEntry>>,
}
pub(super) struct BeforeEntry {
    pub(super) registration: ToolBeforeRegistration,
    pub(super) binding: ToolBeforeBinding,
}
pub(super) struct BeforeSnapshot {
    pub(super) entries: Vec<Arc<BeforeEntry>>,
    pub(super) missing_required: bool,
}

pub(super) struct AdmissionChecks<'a> {
    pub(super) guards: &'a GuardSnapshot,
    pub(super) before: &'a BeforeSnapshot,
    pub(super) ask: Option<&'a AskSnapshot>,
    pub(super) after: &'a AfterSnapshot,
    pub(super) rewritten: &'a [tool_execution_contracts::ToolInputRewriteRegistration],
}

/// Bounded, authority-pinned registration state shared by every Runtime face.
///
/// This component implements the catalog behavior only. It neither publishes a
/// second Service nor claims to implement execution or an in-flight drain. A
/// later execution adapter must admit against this exact state and registration
/// instance, rather than executing callbacks obtained from presentation data.
pub struct LocalToolRegistry {
    diagnostics: super::diagnostics::Diagnostics,
    authority: ToolAuthorityVerifier,
    schema_cache: Mutex<query::ProjectionCache>,
    state: Mutex<State>,
    view: ToolRegistryViewReference,
    changed: Option<Arc<RegistryObserver>>,
}
type RegistryObserver = dyn Fn(ToolRegistryChangedNotice, Option<observability_service_contracts::OperationReference>)
    + Send
    + Sync;
impl LocalToolRegistry {
    /// All queries still authorize against live state; the formal writer is
    /// an observation dependency, never an authorization cache or executor.
    pub fn new(
        authority: ToolAuthorityVerifier,
        recorder: observability_service_contracts::OperationRecorder,
    ) -> Self {
        Self {
            diagnostics: super::diagnostics::Diagnostics::new(recorder),
            authority,
            schema_cache: Mutex::new(query::ProjectionCache::default()),
            state: Mutex::new(State::default()),
            view: ToolRegistryViewReference::from_runtime_generation(Arc::new(())),
            changed: None,
        }
    }

    /// Test seam: install a finite projection cache. Production uses the
    /// unbounded default, but eviction behaviour is still verified explicitly.
    #[cfg(test)]
    pub(crate) fn with_schema_cache(mut self, entries: NonZeroUsize, bytes: NonZeroUsize) -> Self {
        self.schema_cache = Mutex::new(query::ProjectionCache::new(entries, bytes));
        self
    }
    pub(super) fn with_notifications(
        mut self,
        generation: Arc<()>,
        changed: Arc<RegistryObserver>,
    ) -> Self {
        self.view = ToolRegistryViewReference::from_runtime_generation(generation);
        self.changed = Some(changed);
        self
    }
    fn publish_change(
        &self,
        revision: u64,
        change: ToolRegistryViewChange,
        link: Option<observability_service_contracts::OperationReference>,
    ) {
        // Only the Runtime's bounded enqueue is installed here; no external
        // listener is run on this synchronous catalog call or under its lock.
        if let Some(changed) = &self.changed {
            changed(
                ToolRegistryChangedNotice {
                    view: self.view.clone(),
                    revision,
                    change,
                },
                link,
            );
        }
    }

    fn state(&self) -> Result<MutexGuard<'_, State>, ToolRuntimeError> {
        let state = self
            .state
            .lock()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        if state.retired {
            return Err(ToolRuntimeError::Unavailable);
        }
        Ok(state)
    }

    /// Permanently closes this registry view and discards its registrations.
    /// Old policies, snapshots and control handles cannot reopen it. This is a
    /// catalog retirement receipt, not evidence that callbacks have drained.
    pub fn retire(&self) -> Result<(), ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Retire,
                ));
        let mut changed = false;
        let result = (|| {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            if state.retired {
                return Ok(());
            }
            state.retired = true;
            changed = true;
            // Closure is a terminal version component. At MAX it still wins over
            // every delayed update; never wrap or prevent physical retirement.
            state.version = state.version.saturating_add(1);
            let revision = state.version;
            let entries = std::mem::take(&mut state.entries);
            let presentations = std::mem::take(&mut state.presentations);
            let discovery = std::mem::take(&mut state.discovery);
            let before = std::mem::take(&mut state.before);
            let ask = std::mem::take(&mut state.ask);
            let rewrites = std::mem::take(&mut state.rewrites);
            let cached = self.clear_projection_cache();
            let after = std::mem::take(&mut state.after);
            let guards = Self::remove_guards(&mut state, None);
            drop(state);
            self.record_cache_clear(
                &cached,
                observability_service_contracts::RecordedCacheReason::Retire,
                &observation,
            );
            drop(cached);
            observation.outcome(observability_service_contracts::OperationOutcome::Success);
            self.publish_change(
                revision,
                ToolRegistryViewChange::Retired,
                observation.reference(),
            );
            // Dropping a callback can drop captured domain resources. Never run
            // their destructors while holding the registry's linearization lock.
            drop(entries);
            drop(presentations);
            drop(discovery);
            drop(before);
            drop(ask);
            drop(rewrites);
            drop(after);
            drop(guards);
            Ok(())
        })();
        if result.is_ok() && !changed {
            observation.outcome(observability_service_contracts::OperationOutcome::NoChange);
        }
        observation.result(result)
    }

    /// Resolve a winner before applying access. A denied shadow does not expose
    /// a less restricted definition with the same name.
    fn resolve<'a>(state: &'a State, name: &ToolName, scope: &ScopeKey) -> Option<&'a Arc<Entry>> {
        names::visible(state, scope).get(name).copied()
    }

    fn mapped_info(
        entry: &Arc<Entry>,
        mapping: &names::Mapping<'_>,
        access: &ToolAccessPolicy,
    ) -> ToolInfo {
        entry.info(
            mapping
                .iter()
                .filter(|(name, current)| {
                    *name != entry.registration.name()
                        && Arc::ptr_eq(entry, current)
                        && access.permits(name, &entry.definition.required_capabilities)
                })
                .map(|(name, _)| name.clone())
                .collect(),
        )
    }

    pub(super) fn bind_info(
        &self,
        name: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<(Arc<Entry>, ToolInfo), ToolRuntimeError> {
        self.authority.validate_policy(access)?;
        let state = self.state()?;
        let mapping = names::visible(&state, access.scope());
        if !access.permits_name(name) {
            return Err(ToolRuntimeError::NotVisible { name: name.clone() });
        }
        let entry = mapping
            .get(name)
            .ok_or_else(|| ToolRuntimeError::NotFound { name: name.clone() })?;
        if !access.permits(name, &entry.definition.required_capabilities)
            || !access.permits(
                entry.registration.name(),
                &entry.definition.required_capabilities,
            )
        {
            return Err(ToolRuntimeError::NotVisible { name: name.clone() });
        }
        Ok(((*entry).clone(), Self::mapped_info(entry, &mapping, access)))
    }

    pub(super) fn check_registration(
        &self,
        registration: &ToolRegistration,
        requested: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<(), ToolRuntimeError> {
        self.authority.validate_policy(access)?;
        let state = self.state()?;
        Self::check_requested_in(&state, registration, requested, access)
    }
    fn check_requested_in(
        state: &State,
        registration: &ToolRegistration,
        requested: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<(), ToolRuntimeError> {
        let current = Self::resolve(state, requested, access.scope());
        if !current.is_some_and(|current| &current.registration == registration) {
            return Err(ToolRuntimeError::StaleRegistration {
                name: requested.clone(),
            });
        }
        let current = current.expect("the exact binding was checked");
        if !access.permits(requested, &current.definition.required_capabilities)
            || !access.permits(
                registration.name(),
                &current.definition.required_capabilities,
            )
        {
            return Err(ToolRuntimeError::NotVisible {
                name: requested.clone(),
            });
        }
        Ok(())
    }
    /// The lock orders unregister and admission. The returned lease owns the
    /// exact definition until the real callback and its captures are released.
    pub(super) fn admit(
        &self,
        entry: &Arc<Entry>,
        prepared: &tool_execution_contracts::ToolPreparedData,
        checks: AdmissionChecks<'_>,
    ) -> Result<ExecutionLease, ToolRuntimeError> {
        let AdmissionChecks {
            guards,
            before,
            ask,
            after,
            rewritten,
        } = checks;
        let access = prepared.context().access();
        self.authority.validate_policy(access)?;
        let state = self.state()?;
        // Revalidate the original requested name before dependency checks. A
        // new alias winner must not inherit an old preparation's execution.
        Self::check_requested_in(&state, &entry.registration, &prepared.call().name, access)?;
        Self::check_after(&state, access, after)?;
        Self::check_guards(&state, &entry.registration, guards)?;
        Self::check_required_rewrites_in(
            &state,
            access,
            entry.definition.required_rewrites(),
            rewritten,
        )?;
        if let Some(ask) = ask {
            Self::check_ask(&state, access, ask)?;
        }
        let current: Vec<_> = state
            .before
            .iter()
            .filter(|entry| access.inherits(entry.registration.scope()))
            .collect();
        if current.len() != before.entries.len()
            || before.missing_required
            || before.entries.iter().any(|entry| {
                !entry.binding.is_active() || !current.iter().any(|live| Arc::ptr_eq(live, entry))
            })
        {
            return Err(ToolRuntimeError::Unavailable);
        }
        if !access.permits(
            entry.registration.name(),
            &entry.definition.required_capabilities,
        ) {
            return Err(ToolRuntimeError::NotVisible {
                name: entry.registration.name().clone(),
            });
        }
        // Host admission binding runs after the registry gate is released. It
        // records ownership only; the exact registration was checked above.
        Ok(ExecutionLease {
            entry: entry.clone(),
        })
    }
    pub(super) fn register_before(
        &self,
        binding: ToolBeforeBinding,
    ) -> Result<ToolBeforeRegistration, ToolRuntimeError> {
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
                    .before
                    .iter()
                    .any(|entry| entry.registration.id() == binding.id())
            {
                return Err(ToolRuntimeError::Unavailable);
            }
            let version = state
                .before_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let registration =
                ToolBeforeRegistration::new(binding.id().clone(), binding.scope().clone(), version);
            state.before.push(Arc::new(BeforeEntry {
                registration: registration.clone(),
                binding,
            }));
            state.before_version = version;
            Ok(registration)
        })();
        observation.result(result)
    }
    pub(super) fn unregister_before(
        &self,
        registration: &ToolBeforeRegistration,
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
                .before
                .iter()
                .position(|entry| &entry.registration == registration)
            else {
                return Ok(false);
            };
            let version = state
                .before_version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
            let removed = state.before.remove(index);
            state.before_version = version;
            drop(state);
            drop(removed);
            Ok(true)
        })();
        if matches!(&result, Ok(false)) {
            observation.outcome(observability_service_contracts::OperationOutcome::NoChange);
        }
        observation.result(result)
    }
    pub(super) fn before_snapshot(
        &self,
        access: &ToolAccessPolicy,
        required: &[ToolPolicyId],
    ) -> Result<BeforeSnapshot, ToolRuntimeError> {
        self.authority.validate_policy(access)?;
        let state = self.state()?;
        let mut entries: Vec<_> = state
            .before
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
        // The public waterfall owns required-policy enforcement; the registry
        // only snapshots the admission entries still registered here.
        let _ = required;
        let missing_required = false;
        Ok(BeforeSnapshot {
            entries,
            missing_required,
        })
    }
}

pub(super) struct ExecutionLease {
    pub(super) entry: Arc<Entry>,
}

impl LocalToolRegistry {
    pub(super) fn register_precompiled(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
        schema: Option<InputSchema>,
        presentation: Option<ToolPresentation>,
        observation: &super::diagnostics::Span,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        self.authority.validate_scope(scope)?;
        definition.validate()?;
        self.authority
            .validate_capabilities(&definition.required_capabilities)?;
        for required in definition.required_rewrites() {
            self.authority.validate_scope(required.scope())?;
        }
        // Declare before the state guard so a rejected candidate releases
        // captured domain callbacks after that guard, including counter errors.
        let candidate;
        let mut state = self.state()?;
        for existing in &state.entries {
            let existing_scope = existing.registration.scope();
            let overlaps = scope.contains(existing_scope) || existing_scope.contains(scope);
            let collision = std::iter::once(&definition.name)
                .chain(&definition.aliases)
                .find(|name| {
                    *name == existing.registration.name()
                        || existing.definition.aliases.contains(name)
                });
            if let Some(collision) = collision
                && overlaps
                && (options.conflict == ToolConflictPolicy::Reject
                    || (scope == existing_scope && options.priority == existing.options.priority))
            {
                return Err(ToolRuntimeError::Duplicate {
                    name: collision.clone(),
                });
            }
        }
        let generation = state
            .registration_generation
            .checked_add(1)
            .ok_or(ToolRuntimeError::Unavailable)?;
        let registration =
            ToolRegistration::new(scope.clone(), definition.name.clone(), generation);
        candidate = Arc::new(Entry {
            registration: registration.clone(),
            definition: Arc::new(definition),
            schema,
            options,
        });
        let changes_view = names::changes_view(&state, Some(&candidate), None);
        let revision = if changes_view {
            state
                .version
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?
        } else {
            state.version
        };
        state.entries.push(candidate);
        if let Some(presentation) = presentation {
            state
                .presentations
                .push((registration.clone(), presentation));
        }
        state.registration_generation = generation;
        state.version = revision;
        let cached = self.clear_projection_cache();
        drop(state);
        self.record_cache_clear(
            &cached,
            observability_service_contracts::RecordedCacheReason::Register,
            observation,
        );
        drop(cached);
        observation.outcome(observability_service_contracts::OperationOutcome::Success);
        if changes_view {
            self.publish_change(
                revision,
                ToolRegistryViewChange::Registered {
                    scope: scope.reference(),
                    registration_generation: generation,
                },
                observation.reference(),
            );
        }
        Ok(registration)
    }
}

impl LocalToolRegistry {
    /// Record an explicit session discovery update and invalidate projections.
    pub(crate) fn discover_for_session(
        &self,
        session: &core_contracts::SessionId,
        names: &std::collections::BTreeSet<ToolName>,
        access: &ToolAccessPolicy,
    ) -> Result<DiscoveryReceipt, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Query(
                    observability_service_contracts::QueryOperation::Schemas,
                ));
        let result = (|| {
            let mut state = self.state()?;
            let receipt = self
                .discover_in(&mut state, session, names, access)
                .map_err(|error| match error {
                    DiscoveryError::Runtime(error) => error,
                    DiscoveryError::NotDeferred { name } => ToolRuntimeError::InvalidInput {
                        name,
                        detail: "tool is not eligible for deferred discovery".into(),
                    },
                })?;
            let cached = self.clear_projection_cache();
            drop(state);
            self.record_cache_clear(
                &cached,
                observability_service_contracts::RecordedCacheReason::Register,
                &observation,
            );
            drop(cached);
            Ok(receipt)
        })();
        observation.result(result)
    }

    /// Register a definition together with its discovery presentation hints.
    pub(super) fn register_with_presentation(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
        presentation: ToolPresentation,
        schema: Option<super::schema::InputSchema>,
        observation: &super::diagnostics::Span,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        self.register_precompiled(
            scope,
            definition,
            options,
            schema,
            Some(presentation),
            observation,
        )
    }
}

impl ToolCatalog for LocalToolRegistry {
    fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Register,
                ));
        let result =
            self.register_precompiled(scope, definition, options, None, None, &observation);
        observation.result(result)
    }

    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Unregister,
                ));
        let result = (|| {
            self.authority.validate_scope(registration.scope())?;
            let mut state = self.state()?;
            let Some(index) = state
                .entries
                .iter()
                .position(|entry| &entry.registration == registration)
            else {
                return Ok(false);
            };
            let changes_view = names::changes_view(&state, None, Some(registration));
            let revision = if changes_view {
                state
                    .version
                    .checked_add(1)
                    .ok_or(ToolRuntimeError::Unavailable)?
            } else {
                state.version
            };
            let removed = state.entries.remove(index);
            state
                .presentations
                .retain(|(current, _)| current != registration);
            let guards = Self::remove_guards(&mut state, Some(registration));
            state.version = revision;
            let cached = self.clear_projection_cache();
            drop(state);
            self.record_cache_clear(
                &cached,
                observability_service_contracts::RecordedCacheReason::Unregister,
                &observation,
            );
            drop(cached);
            observation.outcome(observability_service_contracts::OperationOutcome::Success);
            if changes_view {
                self.publish_change(
                    revision,
                    ToolRegistryViewChange::Unregistered {
                        scope: registration.scope().reference(),
                        registration_generation: registration.generation(),
                    },
                    observation.reference(),
                );
            }
            drop(removed);
            drop(guards);
            Ok(true)
        })();
        if matches!(&result, Ok(false)) {
            observation.outcome(observability_service_contracts::OperationOutcome::NoChange);
        }
        observation.result(result)
    }

    fn schemas(&self, query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        self.query_schemas(query)
    }

    fn lookup(
        &self,
        name: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        let observation =
            self.diagnostics
                .root(observability_service_contracts::OperationKind::Query(
                    observability_service_contracts::QueryOperation::Lookup,
                ));
        let result = (|| {
            self.authority.validate_policy(access)?;
            let state = self.state()?;
            if !access.permits_name(name) {
                return Err(ToolRuntimeError::NotVisible { name: name.clone() });
            }
            let mapping = names::visible(&state, access.scope());
            let Some(entry) = mapping.get(name) else {
                return Ok(None);
            };
            if !access.permits(name, &entry.definition.required_capabilities)
                || !access.permits(
                    entry.registration.name(),
                    &entry.definition.required_capabilities,
                )
            {
                return Err(ToolRuntimeError::NotVisible { name: name.clone() });
            }
            Ok(Some(Self::mapped_info(entry, &mapping, access)))
        })();
        observation.result(result)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/registry/notices.rs"]
mod notices_tests;
